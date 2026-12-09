//! In-process offscreen preview host for `water preview --backend winui`.
//!
//! `WinUI` 3 owns the STA UI thread inside `Application::Start`, while
//! [`waterui_preview_host::drive`] drives a [`MountedSession`] synchronously.
//! [`run`] bridges the two without nested Win32 modal loops:
//!
//! 1. `Application::Start` initializes the `WinUI` runtime, `GpuRuntime`,
//!    theme resources, and `ResourceContext` on the UI thread.
//! 2. [`WinUiOffscreenRenderer`] implements [`OffscreenMount`], mounting the
//!    view tree inside a fixed-size `Grid` on a `Window` under a fresh
//!    [`ContentLedger`] and spawning a UI-thread command loop that owns the
//!    non-`Send` XAML/Composition state.
//! 3. A dedicated worker thread owns the `Send` [`WinUiOffscreenSession`] handle
//!    and runs [`waterui_preview_host::drive`]. Each `await_content`, `pump_at`,
//!    and `capture_at` request runs on the real `DispatcherQueue` via
//!    `ICompositionGraphicsDevice4::CaptureAsync` + `Direct3D` 11 staging
//!    readback.
//! 4. Dropping the session closes the preview window and calls
//!    `Application::Exit`, unwinding `Application::Start` cleanly.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::{Arc, Mutex, mpsc};
use std::task::Poll;
use std::time::{Duration, Instant};

use accesskit::{ActionRequest, NodeId};
use executor_core::{LocalExecutor as _, Task as _};
use nami::Signal as _;
use waterui::theme::{
    ColorScheme, color::Background, install_color_scheme, installed_color_signal,
};
use waterui_backend_core::input::InputEvent;
use waterui_backend_core::offscreen::{
    Capture, CaptureColor, CapturedFrame, FrameAlpha, HdrFrame, MountRequest, MountedSession,
    OffscreenMount, OffscreenSession, PumpOutcome,
};
use waterui_capture::RenderResult;
use waterui_capture::content_ledger::{ContentError, ContentLedger};
use waterui_capture::view_renderer::RenderError;
use waterui_controls::input::ContentType;
use waterui_core::handler::ViewBuilder;
use waterui_core::{AnyView, Environment};
use waterui_graphics::gpu::{GpuRuntime, wgpu};
use waterui_preview_host::PreviewHostError;
use waterui_preview_protocol::run::{PreviewColorScheme, PreviewRunConfig};
use waterui_resources::ResourceContext;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
};
use windows::core::Interface as _;
use windows_core::Interface;
use windows_numerics::{Vector2, Vector3};

use crate::app_shim::{create_application, install_xaml_controls_resources};
#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::bootstrap::{bootstrap_runtime, initialize_ui_thread};
use crate::executor::{DeferredDispatcherExecutor, DispatcherQueueExecutor, UiThread};
use crate::renderer::WinUiRenderer;
use crate::util::{children, framework, solid_brush};

/// Linear `sRGB` (`scRGB`) to linear `Display P3` primaries matrix, matching `src/gpu.rs`.
const SRGB_TO_P3: [[f32; 3]; 3] = [
    [0.822_461_96, 0.177_538_04, 0.0],
    [0.033_194_2, 0.966_805_8, 0.0],
    [0.017_082_632, 0.072_397_44, 0.910_519_96],
];

type OutcomeSlot = Arc<Mutex<Option<Result<(), PreviewError>>>>;
type WorkerSlot = Arc<Mutex<Option<std::thread::JoinHandle<()>>>>;

/// Why a `WinUI` preview run failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PreviewError {
    /// Bootstrapping the Windows App Runtime or starting `WinUI` failed.
    #[error("WinUI preview startup failed: {0}")]
    Bootstrap(#[from] windows_core::Error),
    /// Mounting the preview view into an offscreen session failed.
    #[error(transparent)]
    Mount(#[from] RenderError),
    /// The preview host failed to settle, capture, or write the run output.
    #[error(transparent)]
    Host(#[from] PreviewHostError<CaptureFailure>),
    /// The preview driver thread panicked before completing.
    #[error("the WinUI preview driver thread panicked")]
    WorkerPanicked,
    /// `Application::Start` returned before the preview run produced a result.
    #[error("the WinUI message loop exited before the preview completed")]
    RunLoopExited,
}

/// Why reading back a `WinUI` Composition frame failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CaptureFailure {
    /// The UI thread shut down before answering the capture request.
    #[error("the WinUI preview UI thread closed before answering the request")]
    Closed,
    /// The requested capture size rounded to zero pixels in width or height.
    #[error("cannot capture an empty preview surface")]
    EmptyFrame,
    /// A `WinRT` Composition or XAML operation failed.
    #[error("WinRT capture failed: {0}")]
    WinRt(#[from] windows_core::Error),
    /// A `Direct3D` 11 or `DXGI` readback operation failed.
    #[error("Direct3D 11 readback failed: {0}")]
    D3d11(#[from] windows::core::Error),
}

/// Per-frame timing breakdown reported by [`WinUiOffscreenSession`].
#[derive(Debug, Clone, Copy, Default)]
pub struct WinUiFrameProfile;

/// Offscreen renderer that mounts a live `WaterUI` tree into a `WinUI` 3
/// surface for Composition capture.
#[derive(Debug, Clone)]
pub struct WinUiOffscreenRenderer {
    ui: UiThread,
    application: Option<Application>,
    color_scheme: Option<PreviewColorScheme>,
}

impl WinUiOffscreenRenderer {
    /// Creates an offscreen renderer bound to `ui`'s `WinUI` dispatcher.
    ///
    /// When `application` is `Some`, dropping the mounted session calls
    /// `Application::Exit` after closing the capture window.
    #[must_use]
    pub const fn new(
        ui: UiThread,
        application: Option<Application>,
        color_scheme: Option<PreviewColorScheme>,
    ) -> Self {
        Self {
            ui,
            application,
            color_scheme,
        }
    }
}

/// A live `WinUI` offscreen session driven by [`waterui_preview_host::drive`].
///
/// The handle itself is `Send` so a worker thread can run the synchronous
/// [`MountedSession`] protocol while every XAML, Composition, and `Direct3D` 11
/// call executes on the `WinUI` STA UI thread.
#[derive(Debug)]
pub struct WinUiOffscreenSession {
    commands: async_channel::Sender<SessionCommand>,
    frame_alpha: FrameAlpha,
}

enum SessionCommand {
    AwaitContent {
        deadline: Duration,
        reply: mpsc::SyncSender<Result<(), ContentError>>,
    },
    Capture {
        reply: mpsc::SyncSender<Result<Capture, CaptureFailure>>,
    },
    Pump {
        capture: bool,
        reply: mpsc::SyncSender<Result<Option<Capture>, CaptureFailure>>,
    },
    RequestRedraw,
    Shutdown,
}

impl Drop for WinUiOffscreenSession {
    fn drop(&mut self) {
        let _ = self.commands.try_send(SessionCommand::Shutdown);
    }
}

impl OffscreenMount for WinUiOffscreenRenderer {
    type Session = WinUiOffscreenSession;

    fn mount(
        &self,
        content: impl ViewBuilder,
        env: &Environment,
        request: MountRequest,
    ) -> Result<Self::Session, RenderError> {
        let state = MountedUiState::mount(
            &self.ui,
            self.application.clone(),
            self.color_scheme,
            &content,
            env,
            request,
        )?;
        let (commands_tx, commands_rx) = async_channel::unbounded();
        let executor = DispatcherQueueExecutor::new(&self.ui);
        executor
            .spawn_local(async move {
                drive_ui_commands(state, commands_rx).await;
            })
            .detach();
        Ok(WinUiOffscreenSession {
            commands: commands_tx,
            frame_alpha: FrameAlpha::Premultiplied,
        })
    }
}

impl OffscreenSession for WinUiOffscreenSession {
    type Profile = WinUiFrameProfile;

    fn pump_at(&mut self, _at: Instant, capture: bool) -> PumpOutcome<Self::Profile> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let captured = if self
            .commands
            .send_blocking(SessionCommand::Pump {
                capture,
                reply: reply_tx,
            })
            .is_ok()
        {
            reply_rx.recv().ok().and_then(Result::ok).flatten()
        } else {
            None
        };
        let (frame, hdr_frame) = match captured {
            Some(Capture {
                frame: CapturedFrame::Sdr(sdr),
                ..
            }) => (Some(sdr), None),
            Some(Capture {
                frame: CapturedFrame::Hdr(hdr),
                ..
            }) => (None, Some(hdr)),
            None => (None, None),
        };
        PumpOutcome {
            rebuilt: false,
            profile: WinUiFrameProfile,
            tree_update: None,
            content_types: BTreeMap::<NodeId, ContentType>::new(),
            frame,
            hdr_frame,
            device_lost: false,
            ui_focus: None,
        }
    }

    fn is_settled(&self) -> bool {
        true
    }

    fn is_settled_except_perpetual(&self) -> bool {
        true
    }

    fn has_pending_semantic_update(&self) -> bool {
        false
    }

    fn perform_accessibility_action(&mut self, _request: ActionRequest) -> bool {
        false
    }

    fn push_input_event(&mut self, _event: InputEvent) {}

    fn request_redraw(&mut self) {
        let _ = self.commands.try_send(SessionCommand::RequestRedraw);
    }

    fn clear_ui_focus(&mut self) -> bool {
        false
    }

    fn wait_for_local_work(&self, timeout: Duration) -> bool {
        if !timeout.is_zero() {
            std::thread::sleep(timeout.min(Duration::from_millis(16)));
        }
        false
    }
}

impl MountedSession for WinUiOffscreenSession {
    type Failure = CaptureFailure;

    fn frame_alpha(&self) -> FrameAlpha {
        self.frame_alpha
    }

    fn await_content(&mut self, _at: Instant, deadline: Duration) -> Result<(), ContentError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .commands
            .send_blocking(SessionCommand::AwaitContent {
                deadline,
                reply: reply_tx,
            })
            .is_err()
        {
            return Ok(());
        }
        reply_rx.recv().unwrap_or(Ok(()))
    }

    fn capture_at(&mut self, _at: Instant) -> Result<Capture, Self::Failure> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.commands
            .send_blocking(SessionCommand::Capture { reply: reply_tx })
            .map_err(|_| CaptureFailure::Closed)?;
        reply_rx.recv().map_err(|_| CaptureFailure::Closed)?
    }
}

/// Runs a `WinUI` preview binary according to `config`.
///
/// This is the entry point generated preview crates invoke via
/// `[package.metadata.waterui.preview-backends.winui]`.
///
/// # Errors
///
/// Returns [`PreviewError`] when the Windows App Runtime cannot be
/// bootstrapped, the view fails to mount, owed content times out or fails,
/// Composition capture fails, or output encoding fails.
pub fn run(
    compose: impl FnOnce(Environment) -> Environment + 'static,
    view: impl Fn() -> AnyView + 'static,
    resources: ResourceContext,
    config: PreviewRunConfig,
) -> Result<(), PreviewError> {
    run_session(compose, view, resources, config, |mut session, config| {
        waterui_preview_host::drive(&mut session, config.mode(), config.content_deadline())
            .map_err(PreviewError::from)
    })
}

/// Boots `WinUI`, mounts `view` under the composed environment, and hands the
/// live [`WinUiOffscreenSession`] to `drive` on a worker thread while the main
/// thread pumps `Application::Start`.
///
/// # Errors
///
/// Returns [`PreviewError`] when startup, mount, or `drive` fails.
///
/// # Panics
///
/// Panics if the `WinUI` `Application::Start` callback runs more than once or
/// if the dispatcher queue is absent inside `Application::Start`.
pub fn run_session(
    compose: impl FnOnce(Environment) -> Environment + 'static,
    view: impl Fn() -> AnyView + 'static,
    resources: ResourceContext,
    config: PreviewRunConfig,
    drive: impl FnOnce(WinUiOffscreenSession, PreviewRunConfig) -> Result<(), PreviewError>
    + Send
    + 'static,
) -> Result<(), PreviewError> {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .try_init();

    bootstrap_runtime()?;
    initialize_ui_thread()?;

    let deferred = DeferredDispatcherExecutor::new();
    let _ = executor_core::try_init_global_executor(native_executor::NativeExecutor::new());
    let _ = executor_core::try_init_local_executor(
        waterui::task::monitored_local_executor_with_probes(
            deferred.clone(),
            waterui::task::RefreshRate::HEADLESS,
            None::<Arc<dyn waterui::task::RuntimeProbe>>,
        ),
    );

    let outcome: OutcomeSlot = Arc::new(Mutex::new(None));
    let worker: WorkerSlot = Arc::new(Mutex::new(None));
    let launch_slot = RefCell::new(Some(LaunchRequest {
        compose,
        view,
        resources,
        config,
        drive,
        outcome: Arc::clone(&outcome),
        worker: Arc::clone(&worker),
    }));

    Application::Start(&ApplicationInitializationCallback::new(move |_params| {
        deferred
            .activate()
            .expect("UI thread DispatcherQueue missing inside Application::Start");
        let request = launch_slot
            .borrow_mut()
            .take()
            .expect("Application::Start callback ran twice");
        start_preview_application(request);
    }))?;

    if let Some(handle) = worker.lock().expect("preview worker mutex poisoned").take()
        && handle.join().is_err()
    {
        return Err(PreviewError::WorkerPanicked);
    }

    outcome
        .lock()
        .expect("preview outcome mutex poisoned")
        .take()
        .unwrap_or(Err(PreviewError::RunLoopExited))
}

struct LaunchRequest<C, V, D> {
    compose: C,
    view: V,
    resources: ResourceContext,
    config: PreviewRunConfig,
    drive: D,
    outcome: OutcomeSlot,
    worker: WorkerSlot,
}

fn start_preview_application<C, V, D>(request: LaunchRequest<C, V, D>)
where
    C: FnOnce(Environment) -> Environment + 'static,
    V: Fn() -> AnyView + 'static,
    D: FnOnce(WinUiOffscreenSession, PreviewRunConfig) -> Result<(), PreviewError> + Send + 'static,
{
    let color_scheme = request.config.color_scheme();
    let app = create_application(Box::new(move || {
        let application = Application::Current()?;
        install_xaml_controls_resources(&application)?;
        application
            .cast::<IApplication3>()?
            .SetDispatcherShutdownMode(DispatcherShutdownMode::OnExplicitShutdown)?;

        let revoker = application.UnhandledException(|_sender, args| {
            if let Ok(args) = args.ok() {
                let code = args.Exception().unwrap_or_default();
                let message = args.Message().unwrap_or_default();
                tracing::error!(?code, %message, "unhandled XAML exception during preview");
            }
        })?;
        core::mem::forget(revoker);

        waterui_locale::start_system_locale_listener();
        let ui = UiThread::for_current_thread()?;
        let executor = DispatcherQueueExecutor::new(&ui);
        executor
            .spawn_local(async move {
                launch_preview_session(ui, application, request).await;
            })
            .detach();
        Ok(())
    }))
    .expect("Application::compose");

    if let Some(scheme) = color_scheme {
        let requested = match scheme {
            PreviewColorScheme::Light => ApplicationTheme::Light,
            PreviewColorScheme::Dark => ApplicationTheme::Dark,
        };
        let _ = app.SetRequestedTheme(requested);
    }
}

async fn launch_preview_session<C, V, D>(
    ui: UiThread,
    application: Application,
    request: LaunchRequest<C, V, D>,
) where
    C: FnOnce(Environment) -> Environment + 'static,
    V: Fn() -> AnyView + 'static,
    D: FnOnce(WinUiOffscreenSession, PreviewRunConfig) -> Result<(), PreviewError> + Send + 'static,
{
    let LaunchRequest {
        compose,
        view,
        resources,
        config,
        drive,
        outcome,
        worker,
    } = request;

    let mut env = Environment::new();
    match GpuRuntime::new().await {
        Ok(runtime) => {
            env.insert(runtime);
        }
        Err(error) => {
            store_outcome(
                &outcome,
                Err(PreviewError::Mount(RenderError::Gpu(Box::new(error)))),
            );
            let _ = application.Exit();
            return;
        }
    }
    env.insert(resources);
    if let Some(scheme) = config.color_scheme() {
        let color_scheme = match scheme {
            PreviewColorScheme::Light => ColorScheme::Light,
            PreviewColorScheme::Dark => ColorScheme::Dark,
        };
        install_color_scheme(&mut env, nami::Computed::constant(color_scheme));
    }
    if let Err(error) = crate::theme::install(&mut env) {
        store_outcome(&outcome, Err(PreviewError::Bootstrap(error)));
        let _ = application.Exit();
        return;
    }

    let env = compose(env);
    let mount_req = waterui_preview_host::mount_request(&config);
    let offscreen =
        WinUiOffscreenRenderer::new(ui, Some(application.clone()), config.color_scheme());
    let session = match offscreen.mount(view, &env, mount_req) {
        Ok(session) => session,
        Err(error) => {
            store_outcome(&outcome, Err(PreviewError::Mount(error)));
            let _ = application.Exit();
            return;
        }
    };

    let worker_outcome = Arc::clone(&outcome);
    match std::thread::Builder::new()
        .name("waterui-winui-preview".to_owned())
        .spawn(move || {
            let result = drive(session, config);
            store_outcome(&worker_outcome, result);
        }) {
        Ok(handle) => {
            *worker.lock().expect("preview worker mutex poisoned") = Some(handle);
        }
        Err(error) => {
            store_outcome(
                &outcome,
                Err(PreviewError::Mount(RenderError::Capture(Box::new(error)))),
            );
            let _ = application.Exit();
        }
    }
}

fn store_outcome(slot: &OutcomeSlot, value: Result<(), PreviewError>) {
    let mut guard = slot.lock().expect("preview outcome mutex poisoned");
    if guard.is_none() {
        *guard = Some(value);
    }
}

/// UI-thread owner for one mounted offscreen preview surface.
struct MountedUiState {
    window: Window,
    container: UIElement,
    container_fe: FrameworkElement,
    queue: DispatcherQueue,
    application: Option<Application>,
    ledger: ContentLedger,
    capture: CaptureContext,
    logical_width: f32,
    logical_height: f32,
    scale: f32,
    pixel_width: u32,
    pixel_height: u32,
    color: CaptureColor,
}

impl MountedUiState {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "dimensions are clamped to >= 1.0 before converting to pixel counts"
    )]
    fn mount(
        ui: &UiThread,
        application: Option<Application>,
        color_scheme: Option<PreviewColorScheme>,
        content: &impl ViewBuilder,
        env: &Environment,
        request: MountRequest,
    ) -> Result<Self, RenderError> {
        let logical_width = request.size().width.max(1.0);
        let logical_height = request.size().height.max(1.0);
        let scale = if request.scale().is_finite() && request.scale() > 0.0 {
            request.scale()
        } else {
            1.0
        };
        let pixel_width = (f64::from(logical_width) * f64::from(scale))
            .round()
            .max(1.0) as u32;
        let pixel_height = (f64::from(logical_height) * f64::from(scale))
            .round()
            .max(1.0) as u32;

        let ledger = ContentLedger::new();
        let mounted_env = env.extending(ledger.clone());
        let mut renderer = WinUiRenderer::new(ui.clone());
        let root_element = renderer.render(content.build(), &mounted_env);

        let (window, container, container_fe) = build_preview_window(
            &root_element,
            &mounted_env,
            color_scheme,
            logical_width,
            logical_height,
        )
        .map_err(winrt_render_error)?;

        let gpu_runtime = mounted_env
            .get::<GpuRuntime>()
            .ok_or_else(|| RenderError::Host("GpuRuntime missing from Environment".to_owned()))?;
        let visual =
            ElementCompositionPreview::GetElementVisual(&container).map_err(winrt_render_error)?;
        let capture = CaptureContext::new(gpu_runtime.context().device(), &visual)?;

        Ok(Self {
            window,
            container,
            container_fe,
            queue: ui.queue().clone(),
            application,
            ledger,
            capture,
            logical_width,
            logical_height,
            scale,
            pixel_width,
            pixel_height,
            color: request.color(),
        })
    }

    async fn settle(&self, deadline: Duration) -> Result<(), ContentError> {
        let _ = wait_loaded(&self.container_fe, &self.queue, deadline).await;
        let _ = self.container.UpdateLayout();
        let queue = self.queue.clone();
        let container = self.container.clone();
        self.ledger
            .wait(
                deadline,
                sleep_on_dispatcher(&self.queue, deadline),
                move || {
                    let queue = queue.clone();
                    let container = container.clone();
                    async move {
                        let _ = container.UpdateLayout();
                        wait_compositor_frames(2, &queue).await;
                    }
                },
            )
            .await
    }

    async fn capture_frame(&mut self) -> Result<Capture, CaptureFailure> {
        let _ = self.container.UpdateLayout();
        wait_compositor_frames(1, &self.queue).await;
        self.capture
            .capture(
                self.logical_width,
                self.logical_height,
                self.scale,
                self.pixel_width,
                self.pixel_height,
                self.color,
            )
            .await
    }

    fn shutdown(&self) {
        let _ = self.window.Close();
        if let Some(application) = &self.application {
            let _ = application.Exit();
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "logical dimensions are clamped to >= 1.0 before computing integer client bounds"
)]
fn build_preview_window(
    root_element: &UIElement,
    env: &Environment,
    color_scheme: Option<PreviewColorScheme>,
    logical_width: f32,
    logical_height: f32,
) -> windows_core::Result<(Window, UIElement, FrameworkElement)> {
    let container_grid = Grid::new()?;
    let container: UIElement = container_grid.cast()?;
    let container_fe = framework(&container);
    container_fe.SetWidth(f64::from(logical_width))?;
    container_fe.SetHeight(f64::from(logical_height))?;
    container_fe.SetHorizontalAlignment(HorizontalAlignment::Left)?;
    container_fe.SetVerticalAlignment(VerticalAlignment::Top)?;

    if let Some(scheme) = color_scheme {
        let requested = match scheme {
            PreviewColorScheme::Light => ElementTheme::Light,
            PreviewColorScheme::Dark => ElementTheme::Dark,
        };
        container_fe.SetRequestedTheme(requested)?;
    }

    if let Some(bg_signal) = installed_color_signal::<Background>(env) {
        let bg_color = bg_signal.snapshot();
        container_grid
            .cast::<Panel>()?
            .SetBackground(&solid_brush(&bg_color)?)?;
    }

    children(&container_grid).Append(root_element)?;

    // Host the fixed-size `Grid` inside an unconstrained `Canvas` so a
    // preview larger than the runner's virtual desktop still measures and
    // arranges at its exact logical frame size.
    let canvas = Canvas::new()?;
    children(&canvas).Append(&container)?;

    let window = Window::new()?;
    window.SetTitle("WaterUI Preview")?;
    window.SetContent(&canvas.cast::<UIElement>()?)?;

    if color_scheme.is_none() {
        crate::theme::attach(&container_fe, env)?;
    }

    if let Ok(app_window) = window
        .cast::<IWindow2>()
        .and_then(|window2| window2.AppWindow())
        && let Ok(app_window2) = app_window.cast::<IAppWindow2>()
    {
        let client_width = i32::try_from(logical_width.ceil() as u32).unwrap_or(i32::MAX);
        let client_height = i32::try_from(logical_height.ceil() as u32).unwrap_or(i32::MAX);
        let _ = app_window2.ResizeClient(SizeInt32 {
            width: client_width.max(1),
            height: client_height.max(1),
        });
    }

    window.Activate()?;
    Ok((window, container, container_fe))
}

async fn drive_ui_commands(
    mut state: MountedUiState,
    commands: async_channel::Receiver<SessionCommand>,
) {
    while let Ok(command) = commands.recv().await {
        match command {
            SessionCommand::AwaitContent { deadline, reply } => {
                let result = state.settle(deadline).await;
                let _ = reply.send(result);
            }
            SessionCommand::Capture { reply } => {
                let result = state.capture_frame().await;
                let _ = reply.send(result);
            }
            SessionCommand::Pump { capture, reply } => {
                let _ = state.container.UpdateLayout();
                wait_compositor_frames(1, &state.queue).await;
                let result = if capture {
                    state.capture_frame().await.map(Some)
                } else {
                    Ok(None)
                };
                let _ = reply.send(result);
            }
            SessionCommand::RequestRedraw => {
                let _ = state.container.UpdateLayout();
            }
            SessionCommand::Shutdown => {
                break;
            }
        }
    }
    state.shutdown();
}

/// Composition + `Direct3D` 11 state used to capture the preview container's
/// `Visual` and read pixels back to CPU memory.
struct CaptureContext {
    d3d11_device: ID3D11Device,
    d3d11_context: ID3D11DeviceContext,
    capture_device: ICompositionGraphicsDevice4,
    capture_root: Visual,
    staging: Option<ReadbackTargets>,
}

struct ReadbackTargets {
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    default_texture: ID3D11Texture2D,
    staging_texture: ID3D11Texture2D,
}

impl CaptureContext {
    fn new(wgpu_device: &wgpu::Device, visual: &Visual) -> Result<Self, RenderError> {
        let adapter_luid = {
            // SAFETY: `waterui-winui` renders exclusively through wgpu's DX12 backend.
            let device_guard =
                unsafe { wgpu_device.as_hal::<wgpu::hal::api::Dx12>() }.ok_or_else(|| {
                    RenderError::Host("WinUI preview requires the wgpu D3D12 backend".to_owned())
                })?;
            // SAFETY: `raw_device()` is a valid `ID3D12Device` for the guard's lifetime.
            unsafe { device_guard.raw_device().GetAdapterLuid() }
        };

        // SAFETY: standard DXGI factory creation.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
            .map_err(d3d_render_error)?;
        // SAFETY: `adapter_luid` came from the active `ID3D12Device`.
        let adapter: IDXGIAdapter1 =
            unsafe { factory.EnumAdapterByLuid(adapter_luid) }.map_err(d3d_render_error)?;

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut d3d11_device = None;
        let mut d3d11_context = None;
        // SAFETY: valid DXGI adapter and out-pointers for `D3D11CreateDevice`.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&raw mut d3d11_device),
                None,
                Some(&raw mut d3d11_context),
            )
        }
        .map_err(d3d_render_error)?;

        let d3d11_device = d3d11_device
            .ok_or_else(|| RenderError::Host("D3D11CreateDevice returned no device".to_owned()))?;
        let d3d11_context = d3d11_context
            .ok_or_else(|| RenderError::Host("D3D11CreateDevice returned no context".to_owned()))?;
        let multithread: ID3D11Multithread = d3d11_context.cast().map_err(d3d_render_error)?;
        // SAFETY: enables thread-safe Composition access to the shared D3D11 device.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
        }

        let composition_object: ICompositionObject = visual.cast().map_err(winrt_render_error)?;
        let compositor = composition_object
            .Compositor()
            .map_err(winrt_render_error)?;
        let compositor_interop: ICompositorInterop =
            compositor.cast().map_err(winrt_render_error)?;

        let mut graphics_device_raw = std::ptr::null_mut();
        // SAFETY: `d3d11_device` is a live `ID3D11Device` and `graphics_device_raw` is an out-pointer.
        unsafe {
            compositor_interop
                .CreateGraphicsDevice(
                    windows::core::Interface::as_raw(&d3d11_device),
                    &raw mut graphics_device_raw,
                )
                .ok()
                .map_err(winrt_render_error)?;
        }
        if graphics_device_raw.is_null() {
            return Err(RenderError::Host(
                "ICompositorInterop::CreateGraphicsDevice returned null".to_owned(),
            ));
        }
        // SAFETY: `CreateGraphicsDevice` succeeded and transferred one COM reference.
        let graphics_device: CompositionGraphicsDevice =
            unsafe { Interface::from_raw(graphics_device_raw) };
        let capture_device: ICompositionGraphicsDevice4 =
            graphics_device.cast().map_err(winrt_render_error)?;
        let capture_root = build_capture_root(&compositor, visual).map_err(winrt_render_error)?;

        Ok(Self {
            d3d11_device,
            d3d11_context,
            capture_device,
            capture_root,
            staging: None,
        })
    }

    async fn capture(
        &mut self,
        logical_width: f32,
        logical_height: f32,
        scale: f32,
        pixel_width: u32,
        pixel_height: u32,
        color: CaptureColor,
    ) -> Result<Capture, CaptureFailure> {
        if pixel_width == 0 || pixel_height == 0 {
            return Err(CaptureFailure::EmptyFrame);
        }

        self.capture_root.SetSize(Vector2 {
            x: logical_width,
            y: logical_height,
        })?;
        self.capture_root.SetScale(Vector3 {
            x: scale,
            y: scale,
            z: 1.0,
        })?;

        let (pixel_format, dxgi_format) = match color {
            CaptureColor::SdrSrgb | CaptureColor::SdrDisplayP3 => (
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DXGI_FORMAT_B8G8R8A8_UNORM,
            ),
            CaptureColor::HdrDisplayP3 => (
                DirectXPixelFormat::R16G16B16A16Float,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
            ),
        };

        let capture_size = SizeInt32 {
            width: i32::try_from(pixel_width).map_err(|_| CaptureFailure::EmptyFrame)?,
            height: i32::try_from(pixel_height).map_err(|_| CaptureFailure::EmptyFrame)?,
        };
        let surface = self
            .capture_device
            .CaptureAsync(
                &self.capture_root,
                capture_size,
                pixel_format,
                DirectXAlphaMode::Premultiplied,
                1.0,
            )?
            .await?;
        let surface_interop: ICompositionDrawingSurfaceInterop2 = surface.cast()?;

        self.ensure_targets(pixel_width, pixel_height, dxgi_format)?;
        self.readback_surface(&surface_interop, pixel_width, pixel_height, color)
    }

    fn readback_surface(
        &self,
        surface_interop: &ICompositionDrawingSurfaceInterop2,
        pixel_width: u32,
        pixel_height: u32,
        color: CaptureColor,
    ) -> Result<Capture, CaptureFailure> {
        let targets = self
            .staging
            .as_ref()
            .expect("ensure_targets populates staging targets");

        // SAFETY: `default_texture` is a `D3D11_USAGE_DEFAULT` texture on the same
        // D3D11 device with matching dimensions and format.
        unsafe {
            surface_interop
                .CopySurface(
                    windows::core::Interface::as_raw(&targets.default_texture),
                    0,
                    0,
                    std::ptr::null(),
                )
                .ok()?;
            self.d3d11_context
                .CopyResource(&targets.staging_texture, &targets.default_texture);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging_texture` was created with `D3D11_USAGE_STAGING` and
        // `D3D11_CPU_ACCESS_READ`.
        unsafe {
            self.d3d11_context.Map(
                &targets.staging_texture,
                0,
                D3D11_MAP_READ,
                0,
                Some(&raw mut mapped),
            )?;
        }

        let frame = match color {
            CaptureColor::SdrSrgb | CaptureColor::SdrDisplayP3 => {
                // SAFETY: `mapped.pData` stays valid until `Unmap` below.
                let rgba = unsafe {
                    decode_bgra_to_rgba(
                        mapped.pData.cast::<u8>(),
                        mapped.RowPitch,
                        pixel_width,
                        pixel_height,
                    )
                };
                CapturedFrame::Sdr(RenderResult::new(rgba, pixel_width, pixel_height))
            }
            CaptureColor::HdrDisplayP3 => {
                // SAFETY: `mapped.pData` stays valid until `Unmap` below.
                let rgba = unsafe {
                    decode_scrgb_f16_to_p3_f32(
                        mapped.pData.cast::<u8>(),
                        mapped.RowPitch,
                        pixel_width,
                        pixel_height,
                    )
                };
                CapturedFrame::Hdr(HdrFrame::new(pixel_width, pixel_height, rgba, 1.0))
            }
        };

        // SAFETY: matches the `Map` call above on subresource 0.
        unsafe {
            self.d3d11_context.Unmap(&targets.staging_texture, 0);
        }

        Ok(Capture {
            frame,
            alpha: FrameAlpha::Premultiplied,
        })
    }

    fn ensure_targets(
        &mut self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<(), CaptureFailure> {
        let reuse = self.staging.as_ref().is_some_and(|targets| {
            targets.width == width && targets.height == height && targets.format == format
        });
        if reuse {
            return Ok(());
        }

        let default_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0.cast_unsigned(),
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut default_texture = None;
        // SAFETY: valid descriptor and out-pointer.
        unsafe {
            self.d3d11_device.CreateTexture2D(
                &raw const default_desc,
                None,
                Some(&raw mut default_texture),
            )?;
        }
        let default_texture = default_texture.ok_or(CaptureFailure::EmptyFrame)?;

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
            MiscFlags: 0,
        };
        let mut staging_texture = None;
        // SAFETY: valid descriptor and out-pointer.
        unsafe {
            self.d3d11_device.CreateTexture2D(
                &raw const staging_desc,
                None,
                Some(&raw mut staging_texture),
            )?;
        }
        let staging_texture = staging_texture.ok_or(CaptureFailure::EmptyFrame)?;

        self.staging = Some(ReadbackTargets {
            width,
            height,
            format,
            default_texture,
            staging_texture,
        });
        Ok(())
    }
}

/// Builds a detached `ContainerVisual` redirecting `visual` so `CaptureAsync`
/// rasterizes it at the requested DIP size and scale.
fn build_capture_root(compositor: &Compositor, visual: &Visual) -> windows_core::Result<Visual> {
    let root = compositor.CreateContainerVisual()?;
    let redirect = compositor.cast::<ICompositor6>()?.CreateRedirectVisual()?;
    redirect.SetSource(visual)?;
    root.Children()?.InsertAtTop(&redirect.cast::<Visual>()?)?;
    root.cast()
}

/// Copies a mapped `DXGI_FORMAT_B8G8R8A8_UNORM` surface into tightly packed
/// RGBA8 bytes, preserving premultiplied alpha.
///
/// # Safety
///
/// `data` must be readable for at least `row_pitch * (height - 1) + width * 4`
/// bytes.
unsafe fn decode_bgra_to_rgba(data: *const u8, row_pitch: u32, width: u32, height: u32) -> Vec<u8> {
    let width_usize = usize::try_from(width).expect("width fits usize");
    let height_usize = usize::try_from(height).expect("height fits usize");
    let row_pitch_usize = usize::try_from(row_pitch).expect("row pitch fits usize");
    let row_bytes = width_usize * 4;
    let mut out = vec![0_u8; row_bytes * height_usize];
    for y in 0..height_usize {
        // SAFETY: caller guarantees `row_pitch * y + row_bytes` is within the mapped buffer.
        let src_row =
            unsafe { std::slice::from_raw_parts(data.add(y * row_pitch_usize), row_bytes) };
        let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
        for (src, dst) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
    out
}

/// Copies a mapped `DXGI_FORMAT_R16G16B16A16_FLOAT` `scRGB` surface into tightly
/// packed premultiplied linear `Display P3` `f32` RGBA samples.
///
/// # Safety
///
/// `data` must be readable for at least `row_pitch * (height - 1) + width * 8`
/// bytes.
unsafe fn decode_scrgb_f16_to_p3_f32(
    data: *const u8,
    row_pitch: u32,
    width: u32,
    height: u32,
) -> Vec<f32> {
    let width_usize = usize::try_from(width).expect("width fits usize");
    let height_usize = usize::try_from(height).expect("height fits usize");
    let row_pitch_usize = usize::try_from(row_pitch).expect("row pitch fits usize");
    let row_bytes = width_usize * 8;
    let mut out = vec![0.0_f32; width_usize * height_usize * 4];
    for y in 0..height_usize {
        // SAFETY: caller guarantees `row_pitch * y + row_bytes` is within the mapped buffer.
        let src_row =
            unsafe { std::slice::from_raw_parts(data.add(y * row_pitch_usize), row_bytes) };
        let dst_row = &mut out[y * width_usize * 4..(y + 1) * width_usize * 4];
        for (src, dst) in src_row
            .as_chunks::<8>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            let r = f16_to_f32(u16::from_le_bytes([src[0], src[1]]));
            let g = f16_to_f32(u16::from_le_bytes([src[2], src[3]]));
            let b = f16_to_f32(u16::from_le_bytes([src[4], src[5]]));
            let a = f16_to_f32(u16::from_le_bytes([src[6], src[7]]));
            dst[0] = SRGB_TO_P3[0][0] * r + SRGB_TO_P3[0][1] * g + SRGB_TO_P3[0][2] * b;
            dst[1] = SRGB_TO_P3[1][0] * r + SRGB_TO_P3[1][1] * g + SRGB_TO_P3[1][2] * b;
            dst[2] = SRGB_TO_P3[2][0] * r + SRGB_TO_P3[2][1] * g + SRGB_TO_P3[2][2] * b;
            dst[3] = a;
        }
    }
    out
}

/// Decodes an IEEE-754 binary16 bit pattern into `f32`.
fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mantissa = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if mantissa == 0 {
            sign
        } else {
            let shift = mantissa.leading_zeros() - 21;
            let norm_exp = 127 - 14 - shift;
            let norm_mantissa = (mantissa << shift) & 0x03FF;
            sign | (norm_exp << 23) | (norm_mantissa << 13)
        }
    } else if exp == 0x1F {
        sign | 0x7F80_0000 | (mantissa << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (mantissa << 13)
    };
    f32::from_bits(f32_bits)
}

async fn wait_loaded(
    element: &FrameworkElement,
    queue: &DispatcherQueue,
    timeout: Duration,
) -> windows_core::Result<()> {
    if element.IsLoaded()? {
        return Ok(());
    }
    let (tx, rx) = async_channel::bounded::<()>(1);
    let _revoker = element.Loaded(move |_sender, _args| {
        let _ = tx.try_send(());
    })?;
    if element.IsLoaded()? {
        return Ok(());
    }
    let bound = timeout.min(Duration::from_secs(5));
    race_unit(
        async {
            let _ = rx.recv().await;
        },
        sleep_on_dispatcher(queue, bound),
    )
    .await;
    Ok(())
}

async fn wait_compositor_frames(count: usize, queue: &DispatcherQueue) {
    if count == 0 {
        return;
    }
    let (tx, rx) = async_channel::bounded::<()>(1);
    let remaining = Cell::new(count);
    let Ok(_revoker) = CompositionTarget::Rendering(move |_sender, _args| {
        let left = remaining.get().saturating_sub(1);
        remaining.set(left);
        if left == 0 {
            let _ = tx.try_send(());
        }
    }) else {
        return;
    };
    let timeout = Duration::from_millis(250 * u64::try_from(count).unwrap_or(1));
    race_unit(
        async {
            let _ = rx.recv().await;
        },
        sleep_on_dispatcher(queue, timeout),
    )
    .await;
}

struct TimerGuard {
    timer: DispatcherQueueTimer,
    _revoker: windows_core::EventRevoker,
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        let _ = self.timer.Stop();
    }
}

async fn sleep_on_dispatcher(queue: &DispatcherQueue, duration: Duration) {
    if duration.is_zero() {
        return;
    }
    let Ok(timer) = queue.CreateTimer() else {
        return;
    };
    let ticks = i64::try_from((duration.as_nanos() / 100).max(1)).unwrap_or(i64::MAX);
    let _ = timer.SetInterval(windows_time::TimeSpan { duration: ticks });
    let _ = timer.SetIsRepeating(false);
    let (tx, rx) = async_channel::bounded::<()>(1);
    let Ok(revoker) = timer.Tick(move |_sender, _args| {
        let _ = tx.try_send(());
    }) else {
        return;
    };
    let _guard = TimerGuard {
        timer: timer.clone(),
        _revoker: revoker,
    };
    if timer.Start().is_ok() {
        let _ = rx.recv().await;
    }
}

async fn race_unit(first: impl Future<Output = ()>, second: impl Future<Output = ()>) {
    let mut first = pin!(first);
    let mut second = pin!(second);
    poll_fn(|cx| {
        if first.as_mut().poll(cx).is_ready() || second.as_mut().poll(cx).is_ready() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

fn winrt_render_error(error: windows_core::Error) -> RenderError {
    RenderError::Capture(Box::new(error))
}

fn d3d_render_error(error: windows::core::Error) -> RenderError {
    RenderError::Gpu(Box::new(error))
}

#[cfg(test)]
mod tests {
    use super::f16_to_f32;

    #[test]
    fn f16_decode_covers_zero_subnormal_normal_and_specials() {
        assert_eq!(f16_to_f32(0x0000).to_bits(), 0.0_f32.to_bits());
        assert_eq!(f16_to_f32(0x8000).to_bits(), (-0.0_f32).to_bits());
        assert_eq!(f16_to_f32(0x3C00).to_bits(), 1.0_f32.to_bits());
        assert_eq!(f16_to_f32(0xBC00).to_bits(), (-1.0_f32).to_bits());
        assert_eq!(f16_to_f32(0x0001).to_bits(), 2.0_f32.powi(-24).to_bits());
        assert_eq!(
            f16_to_f32(0x03FF).to_bits(),
            (1023.0 * 2.0_f32.powi(-24)).to_bits()
        );
        assert!(f16_to_f32(0x7C00).is_infinite() && f16_to_f32(0x7C00).is_sign_positive());
        assert!(f16_to_f32(0xFC00).is_infinite() && f16_to_f32(0xFC00).is_sign_negative());
        assert!(f16_to_f32(0x7E00).is_nan());
    }
}
