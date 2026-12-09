//! View renderer realizing `WaterUI` views into `WinUI` elements through
//! [`NativeBackend`].

use waterui_accessibility::{
    AccessibilityAdjustable, AccessibilityChildren, AccessibilityCustomActions,
    AccessibilityGeometry, AccessibilityHidden, AccessibilityHint, AccessibilityIdentifier,
    AccessibilityLabel, AccessibilityLiveRegion, AccessibilityRole, AccessibilityState,
    AccessibilityStateSignal, AccessibilityValue,
};
use waterui_animation::FrameRateVote;
use waterui_backend_core::native_backend::{NativeBackend, Realize, report_unprovided};
use waterui_backend_core::{ChildView, NativeBackendFamily};
use waterui_controls::anchored_overlay::AnchoredOverlay;
use waterui_controls::badge::BadgeConfig;
use waterui_controls::button::ButtonConfig;
use waterui_controls::card::CardConfig;
use waterui_controls::disclosure::DisclosureConfig;
use waterui_controls::divider::Divider;
use waterui_controls::progress::ProgressConfig;
use waterui_controls::secure::{DynamicRangeMetadata, Secure};
use waterui_controls::sheet::Sheet;
use waterui_controls::tooltip::Tooltip;
use waterui_core::backend::ErasedPayload;
use waterui_core::dynamic::Dynamic;
use waterui_core::layout::LayoutPriority;
use waterui_core::metadata::{MetadataKey, Retain};
use waterui_core::{AnyView, Environment, Metadata, NativeView, Str, View};
use waterui_graphics::Gradient;
use waterui_graphics::color::Color;
use waterui_interaction::cursor::Cursor;
use waterui_interaction::drag_drop::{Draggable, DropDestination};
use waterui_interaction::event::{LifeCycleHook, OnEvent, TaskHook};
use waterui_interaction::focus::Focused;
use waterui_interaction::gesture::GestureObserver;
use waterui_interaction::interaction::{Hittable, Selected};
use waterui_interaction::key::OnKeyPress;
use waterui_layout::container::{FixedContainer, LazyContainer};
use waterui_layout::pager::PagerConfig;
use waterui_layout::report_size::ReportSize;
use waterui_layout::resizable_split::ResizableSplitConfig;
use waterui_layout::safe_area::IgnoreSafeArea;
use waterui_layout::scroll::ScrollView;
use waterui_layout::spacer::Spacer;
use waterui_shape::background::{GlassBackground, MaterialBackground, MaterialGroup};
use waterui_shape::border::Border;
use waterui_shape::filter::Opacity;
use waterui_shape::floating::Floating;
use waterui_shape::style::{Offset, Rotation, Scale, Shadow};
use waterui_shape::{ClipShape, Mask, ResolvedShape, ResolvedStrokedShape};
use waterui_structural_transition::TransitionSpec;
use waterui_text::TextConfig;
use windows_core::Interface;

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::components;
use crate::executor::{DispatcherQueueExecutor, UiThread};

/// Offscreen view capture is not yet implemented on `WinUI`.
#[cfg(waterui_feature = "capture")]
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedOffscreen;

#[cfg(waterui_feature = "capture")]
impl waterui_capture::ViewRenderer for UnsupportedOffscreen {
    fn render_to_rgba<V: View>(
        &self,
        _view: V,
        _env: &Environment,
        _request: waterui_capture::RenderRequest,
    ) -> impl core::future::Future<
        Output = Result<waterui_capture::RenderResult, waterui_capture::RenderError>,
    > {
        core::future::ready(Err(waterui_capture::RenderError::Host(
            "offscreen view capture is not supported by waterui-winui".to_owned(),
        )))
    }
}

/// Renders `WaterUI` views into native `WinUI` `UIElement`s.
#[derive(Debug, Clone)]
pub struct WinUiRenderer {
    executor: DispatcherQueueExecutor,
    ui: UiThread,
}

impl WinUiRenderer {
    /// Creates a renderer bound to the current thread's `DispatcherQueue`.
    ///
    /// Must be called on the UI thread after the runtime is bootstrapped.
    ///
    /// # Errors
    ///
    /// Returns an error when the current thread has no `DispatcherQueue`.
    pub fn for_current_thread() -> windows_core::Result<Self> {
        Ok(Self::new(UiThread::for_current_thread()?))
    }

    /// Creates a renderer for the UI thread `ui` belongs to.
    #[must_use]
    pub fn new(ui: UiThread) -> Self {
        Self {
            executor: DispatcherQueueExecutor::new(&ui),
            ui,
        }
    }

    /// The executor that marshals work onto the UI thread.
    pub(crate) fn executor(&self) -> &DispatcherQueueExecutor {
        &self.executor
    }

    /// The UI-thread capability components schedule non-`Send` work through.
    pub(crate) fn ui_thread(&self) -> &UiThread {
        &self.ui
    }

    /// Renders a view to a `WinUI` element.
    pub fn render<V: View>(&mut self, view: V, env: &Environment) -> UIElement {
        self.render_node(view, env).into_element()
    }

    /// Renders a view to a [`WinUiNode`] carrying its layout properties.
    pub(crate) fn render_node<V: View>(&mut self, view: V, env: &Environment) -> WinUiNode {
        Realize::child(self, view, env, ())
    }

    /// Renders an `AnyView` to a `WinUI` element.
    pub fn render_any(&mut self, view: AnyView, env: &Environment) -> UIElement {
        self.render(view, env)
    }

    fn unprovided_leaf(&mut self, payload: &str, env: &Environment) -> WinUiNode {
        report_unprovided("waterui-winui", payload);
        self.empty((), env, ())
    }
}

impl NativeBackendFamily for WinUiRenderer {
    type Output = WinUiNode;
    type Ctx = ();
    type Backend<'a> = Self;

    fn reborrow(backend: &mut Self) -> Self {
        backend.clone()
    }
}

impl NativeBackend for WinUiRenderer {
    type Output = WinUiNode;
    type Ctx = ();
    type Family = Self;

    #[cfg(waterui_feature = "webview")]
    type WebViewController = waterui_backend_core::webview::UnavailableWebViewController;

    #[cfg(waterui_feature = "capture")]
    type Offscreen = UnsupportedOffscreen;

    fn with_family<R>(
        &mut self,
        f: impl for<'a> FnOnce(&mut <Self::Family as NativeBackendFamily>::Backend<'a>) -> R,
    ) -> R {
        f(self)
    }

    #[cfg(waterui_feature = "webview")]
    fn web_view_controller(&self) -> Self::WebViewController {
        waterui_backend_core::webview::UnavailableWebViewController
    }

    #[cfg(waterui_feature = "capture")]
    fn offscreen(&self, _env: &Environment) -> Self::Offscreen {
        UnsupportedOffscreen
    }

    // -------------------------------------------------------------------------
    // Natives
    // -------------------------------------------------------------------------

    fn empty(&mut self, (): (), _env: &Environment, (): ()) -> WinUiNode {
        let panel = crate::layout::empty_panel().expect("empty panel");
        let element: UIElement = panel.cast().expect("Panel is a UIElement");
        element
            .SetVisibility(Visibility::Collapsed)
            .expect("UIElement::SetVisibility");
        WinUiNode::fixed(element)
    }

    fn text(&mut self, native: TextConfig, env: &Environment, (): ()) -> WinUiNode {
        components::typography::render_text(native, env, self)
    }

    #[cfg(waterui_feature = "highlight")]
    fn code(
        &mut self,
        _native: waterui_text::code::CodeConfig,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_text::code::CodeConfig", env)
    }

    fn label(&mut self, native: Str, _env: &Environment, (): ()) -> WinUiNode {
        let block = TextBlock::new().expect("TextBlock::new");
        block.SetText(native.as_str()).expect("TextBlock::SetText");
        WinUiNode::fixed(block.cast().expect("TextBlock is a UIElement"))
    }

    fn color(&mut self, native: Color, env: &Environment, (): ()) -> WinUiNode {
        components::graphics::render_color(&native, env, self)
    }

    fn spacer(&mut self, native: Spacer, env: &Environment, (): ()) -> WinUiNode {
        components::layout::render_spacer(&native, env, self)
    }

    fn divider(&mut self, native: Divider, env: &Environment, (): ()) -> WinUiNode {
        components::layout::render_divider(native, env, self)
    }

    fn shape(&mut self, native: ResolvedShape, env: &Environment, (): ()) -> WinUiNode {
        components::graphics::render_shape(&native, env, self)
    }

    fn stroked_shape(
        &mut self,
        _native: ResolvedStrokedShape,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_shape::ResolvedStrokedShape", env)
    }

    fn gradient(&mut self, native: Gradient, env: &Environment, (): ()) -> WinUiNode {
        components::graphics::render_gradient(&native, env, self)
    }

    #[cfg(any(waterui_feature = "gpu", waterui_feature = "cpu"))]
    fn shader_paint(
        &mut self,
        _native: waterui_graphics::ShaderPaintView,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_graphics::ShaderPaintView", env)
    }

    #[cfg(waterui_feature = "canvas")]
    fn canvas(
        &mut self,
        _native: waterui_graphics::backend::CanvasView,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_graphics::backend::CanvasView", env)
    }

    #[cfg(waterui_feature = "gpu")]
    fn gpu(
        &mut self,
        native: waterui_graphics::backend::GpuContentLeaf,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        #[cfg(feature = "gpu")]
        {
            crate::gpu::render_gpu_content(self, native, env)
        }
        #[cfg(not(feature = "gpu"))]
        {
            let _ = native;
            self.unprovided_leaf("waterui_graphics::backend::GpuContentLeaf", env)
        }
    }

    #[cfg(waterui_feature = "gpu")]
    fn external_frame(
        &mut self,
        _native: waterui_graphics::gpu::external::ExternalFrameView,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_graphics::gpu::external::ExternalFrameView", env)
    }

    #[cfg(waterui_feature = "video")]
    fn video(
        &mut self,
        native: waterui_video::video::NativeVideoConfig,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::media::render_video(native, env, self)
    }

    #[cfg(waterui_feature = "video")]
    fn video_player(
        &mut self,
        native: waterui_video::video::NativeVideoPlayerConfig,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::media::render_video_player(native, env, self)
    }

    #[cfg(waterui_feature = "camera")]
    fn camera_preview(
        &mut self,
        _native: waterui_backend_core::media::camera::CameraPreviewConfig,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_media::camera::CameraPreviewConfig", env)
    }

    #[cfg(waterui_feature = "webview")]
    fn web_view(
        &mut self,
        _native: waterui_backend_core::webview::WebViewOpen,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_webview::WebViewOpen", env)
    }

    #[cfg(waterui_feature = "map")]
    fn map(
        &mut self,
        _native: waterui_backend_core::map::MapConfig,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_map::MapConfig", env)
    }

    // -------------------------------------------------------------------------
    // Parents
    // -------------------------------------------------------------------------

    #[cfg(waterui_feature = "avatar")]
    fn avatar<C: ChildView<Self>>(
        &mut self,
        _native: waterui_controls::avatar::AvatarConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::avatar::AvatarConfig", env)
    }

    fn button<C: ChildView<Self>>(
        &mut self,
        native: ButtonConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_button(native, env, self)
    }

    #[cfg(waterui_feature = "link")]
    fn link<C: ChildView<Self>>(
        &mut self,
        _native: waterui_controls::link::LinkConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::link::LinkConfig", env)
    }

    fn badge<C: ChildView<Self>>(
        &mut self,
        _native: BadgeConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::badge::BadgeConfig", env)
    }

    fn card<C: ChildView<Self>>(
        &mut self,
        _native: CardConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::card::CardConfig", env)
    }

    fn disclosure<C: ChildView<Self>>(
        &mut self,
        _native: DisclosureConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::disclosure::DisclosureConfig", env)
    }

    fn progress<C: ChildView<Self>>(
        &mut self,
        native: ProgressConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_progress(native, env, self)
    }

    #[cfg(waterui_feature = "toggle")]
    fn toggle<C: ChildView<Self>>(
        &mut self,
        native: waterui_controls::toggle::ToggleConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_toggle(native, env, self)
    }

    #[cfg(waterui_feature = "slider")]
    fn slider<C: ChildView<Self>>(
        &mut self,
        native: waterui_controls::slider::SliderConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_slider(native, env, self)
    }

    #[cfg(waterui_feature = "stepper")]
    fn stepper<C: ChildView<Self>>(
        &mut self,
        native: waterui_controls::stepper::StepperConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_stepper(native, env, self)
    }

    #[cfg(waterui_feature = "text-field")]
    fn text_field<C: ChildView<Self>>(
        &mut self,
        native: waterui_controls::text_field::TextFieldConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_text_field(native, env, self)
    }

    #[cfg(waterui_feature = "secure-field")]
    fn secure_field<C: ChildView<Self>>(
        &mut self,
        native: waterui_form::secure::SecureFieldConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::controls::render_secure_field(native, env, self)
    }

    #[cfg(waterui_feature = "picker")]
    fn picker<C: ChildView<Self>>(
        &mut self,
        native: waterui_form::picker::PickerConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::pickers::render_picker(&native, env, self)
    }

    #[cfg(waterui_feature = "color-picker")]
    fn color_picker<C: ChildView<Self>>(
        &mut self,
        native: waterui_form::picker::color::ColorPickerConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::pickers::render_color_picker(&native, env, self)
    }

    #[cfg(waterui_feature = "date-picker")]
    fn date_picker<C: ChildView<Self>>(
        &mut self,
        native: waterui_form::picker::date::DatePickerConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::pickers::render_date_picker(&native, env, self)
    }

    #[cfg(waterui_feature = "multi-date-picker")]
    fn multi_date_picker<C: ChildView<Self>>(
        &mut self,
        native: waterui_form::picker::multi_date::MultiDatePickerConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::pickers::render_multi_date_picker(&native, env, self)
    }

    #[cfg(waterui_feature = "calendar")]
    fn calendar<C: ChildView<Self>>(
        &mut self,
        _native: waterui_form::calendar::CalendarConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_form::calendar::CalendarConfig", env)
    }

    #[cfg(waterui_feature = "menu")]
    fn menu<C: ChildView<Self>>(
        &mut self,
        native: waterui_controls::menu::ResolvedMenu<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::menus::render_menu(&native, env, self)
    }

    fn scroll<C: ChildView<Self>>(
        &mut self,
        native: ScrollView<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::layout::render_scroll(native, env, self)
    }

    fn pager<C: ChildView<Self>>(
        &mut self,
        _native: PagerConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_layout::pager::PagerConfig", env)
    }

    fn resizable_split<C: ChildView<Self>>(
        &mut self,
        _native: ResizableSplitConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_layout::resizable_split::ResizableSplitConfig", env)
    }

    fn fixed_container<C: ChildView<Self>>(
        &mut self,
        native: FixedContainer<Vec<C>>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::layout::render_fixed_container(native, env, self)
    }

    fn dynamic<C: ChildView<Self>>(
        &mut self,
        native: Dynamic<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::dynamic::render_dynamic(native, env, self)
    }

    fn lazy_container<C: ChildView<Self>>(
        &mut self,
        native: LazyContainer<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::layout::render_lazy_container(native, env, self)
    }

    #[cfg(waterui_feature = "effects")]
    fn filtered<C: ChildView<Self>>(
        &mut self,
        native: waterui_graphics::backend::FilteredView<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        #[cfg(feature = "gpu")]
        {
            crate::gpu::render_filtered_view(self, native, env)
        }
        #[cfg(not(feature = "gpu"))]
        {
            native.content.realize(self, env, ())
        }
    }

    #[cfg(waterui_feature = "list")]
    fn list<C: ChildView<Self>>(
        &mut self,
        native: waterui_controls::list::ListConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::collections::render_list(&native, env, self)
    }

    #[cfg(waterui_feature = "list")]
    fn list_row<C: ChildView<Self>>(
        &mut self,
        _native: waterui_controls::list::ListRowConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::list::ListRowConfig", env)
    }

    #[cfg(waterui_feature = "table")]
    fn table<C: ChildView<Self>>(
        &mut self,
        _native: waterui_controls::table::TableConfig<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf("waterui_controls::table::TableConfig", env)
    }

    #[cfg(waterui_feature = "navigation")]
    fn navigation_view<C: ChildView<Self>>(
        &mut self,
        native: waterui_navigation::ResolvedNavigationView<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::navigation::render_navigation_view(native, env, self)
    }

    #[cfg(waterui_feature = "navigation")]
    fn navigation_split<C: ChildView<Self>>(
        &mut self,
        native: waterui_navigation::split::NavigationSplitLayout<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::navigation::render_navigation_split(native, env, self)
    }

    #[cfg(waterui_feature = "navigation")]
    fn navigation_stack<C: ChildView<Self>>(
        &mut self,
        native: waterui_navigation::NavigationStackLayout<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::navigation::render_navigation_stack(native, env, self)
    }

    #[cfg(waterui_feature = "navigation")]
    fn tabs<C: ChildView<Self>>(
        &mut self,
        native: waterui_navigation::tab::TabsLayout<C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::collections::render_tabs(native, env, self)
    }

    // -------------------------------------------------------------------------
    // Metadata
    // -------------------------------------------------------------------------

    fn environment<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Environment, C>,
        _env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, &metadata.value, ())
    }

    fn retain<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Retain, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_retain(self, metadata, env)
    }

    fn layout_priority<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<LayoutPriority, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata
            .content
            .realize(self, env, ())
            .with_priority(metadata.value.get())
    }

    fn report_size<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<ReportSize, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_report_size(self, metadata, env)
    }

    fn frame_rate<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<FrameRateVote, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn lifecycle_hook<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<LifeCycleHook, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_lifecycle_hook(self, metadata, env)
    }

    fn task_hook<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<TaskHook, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_task_hook(self, metadata, env)
    }

    fn on_event<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<OnEvent, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_on_event(self, metadata, env)
    }

    fn on_key_press<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<OnKeyPress, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_on_key_press(self, metadata, env)
    }

    fn gesture_observer<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<GestureObserver, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_gesture_observer(self, metadata, env)
    }

    fn selected<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Selected, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn accessibility_adjustable<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityAdjustable, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn accessibility_children<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityChildren, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_children(self, metadata, env)
    }

    fn accessibility_custom_actions<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityCustomActions, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn accessibility_geometry<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityGeometry, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn accessibility_hidden<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityHidden, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_hidden(self, metadata, env)
    }

    fn accessibility_hint<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityHint, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn accessibility_identifier<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityIdentifier, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_identifier(self, metadata, env)
    }

    fn accessibility_label<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityLabel, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_label(self, metadata, env)
    }

    fn accessibility_live_region<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityLiveRegion, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn accessibility_role<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityRole, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_role(self, metadata, env)
    }

    fn accessibility_state<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityState, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_state(self, metadata, env)
    }

    fn accessibility_state_signal<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityStateSignal, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_accessibility_state_signal(self, metadata, env)
    }

    fn accessibility_value<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AccessibilityValue, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn transition<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<TransitionSpec, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn opacity<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Opacity, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_opacity(self, metadata, env)
    }

    fn scale<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Scale, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_scale(self, metadata, env)
    }

    fn rotation<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Rotation, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_rotation(self, metadata, env)
    }

    fn offset<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Offset, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_offset(self, metadata, env)
    }

    fn shadow<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Shadow, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_shadow(self, metadata, env)
    }

    fn border<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Border, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_border(self, metadata, env)
    }

    fn clip_shape<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<ClipShape, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_clip_shape(self, metadata, env)
    }

    fn material_background<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<MaterialBackground, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_material_background(self, metadata, env)
    }

    fn glass_background<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<GlassBackground, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn material_group<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<MaterialGroup, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn floating<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Floating, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn ignore_safe_area<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<IgnoreSafeArea, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn cursor<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Cursor, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_cursor(self, metadata, env)
    }

    fn tooltip<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Tooltip, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn draggable<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Draggable, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_draggable(self, metadata, env)
    }

    fn drop_destination<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<DropDestination, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_drop_destination(self, metadata, env)
    }

    fn hittable<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Hittable, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_hittable(self, metadata, env)
    }

    fn focused<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Focused, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::metadata::apply_focused(self, metadata, env)
    }

    fn secure<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Secure, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn dynamic_range<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<DynamicRangeMetadata, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    #[cfg(waterui_feature = "dialog")]
    fn dialog<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<waterui_controls::dialog::Dialog, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    #[cfg(waterui_feature = "navigation")]
    fn navigation_link_hint<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<waterui_navigation::NavigationLinkHint, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    #[cfg(waterui_feature = "navigation")]
    fn navigation_transition_source<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<waterui_navigation::NavigationTransitionSource, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    #[cfg(waterui_feature = "navigation")]
    fn navigation_transition_destination<C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<waterui_navigation::NavigationTransitionDestination, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    // -------------------------------------------------------------------------
    // Parent metadata
    // -------------------------------------------------------------------------

    fn mask<S: ChildView<Self>, C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Mask<S>, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn anchored_overlay<S: ChildView<Self>, C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<AnchoredOverlay<S>, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    fn sheet<S: ChildView<Self>, C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<Sheet<S>, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    #[cfg(waterui_feature = "menu")]
    fn resolved_context_menu<S: ChildView<Self>, C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<waterui_controls::context_menu::ResolvedContextMenu<S>, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        components::menus::apply_context_menu(self, metadata, env)
    }

    #[cfg(waterui_feature = "snackbar")]
    fn snackbar_host<S: ChildView<Self>, C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<waterui_controls::snackbar::SnackbarHostConfig<S>, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        metadata.content.realize(self, env, ())
    }

    // -------------------------------------------------------------------------
    // Provided (backend-specific / unknown payloads)
    // -------------------------------------------------------------------------

    fn provided<T: NativeView + 'static>(
        &mut self,
        _native: T,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf(core::any::type_name::<T>(), env)
    }

    fn provided_dyn(&mut self, native: ErasedPayload<'_>, env: &Environment, (): ()) -> WinUiNode {
        self.unprovided_leaf(native.type_name(), env)
    }

    fn provided_metadata<K: MetadataKey, C: ChildView<Self>>(
        &mut self,
        metadata: Metadata<K, C>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        report_unprovided("waterui-winui", core::any::type_name::<K>());
        metadata.content.realize(self, env, ())
    }

    fn provided_metadata_dyn(
        &mut self,
        metadata: ErasedPayload<'_>,
        env: &Environment,
        (): (),
    ) -> WinUiNode {
        self.unprovided_leaf(metadata.type_name(), env)
    }
}
