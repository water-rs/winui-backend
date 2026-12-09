//! Layout containers: spacer, fixed/lazy containers, divider, scroll view.

use std::cell::Cell;
use std::rc::Rc;

use nami::{Binding, Signal};
use waterui_backend_core::ChildView;
use waterui_controls::divider::Divider;
use waterui_core::layout::{Point, StretchAxis, SubView};
use waterui_core::{Environment, NativeView as _};
use waterui_layout::container::{FixedContainer, LazyContainer};
use waterui_layout::scroll::{Axis, ScrollTarget, ScrollView};
use waterui_layout::spacer::Spacer;
use windows_core::Interface;

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::executor::enqueue_on_ui_thread;
use crate::layout::layout_panel;
use crate::renderer::WinUiRenderer;
use crate::util::{framework, materialize_views, render_subviews, store_watcher_guard};

/// Renders an invisible spacer element that claims space through `StretchAxis`.
pub(crate) fn render_spacer(
    spacer: &Spacer,
    _env: &Environment,
    _renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = spacer.stretch_axis();
    // A spacer draws nothing; its parent's layout gives it a frame.
    let element = crate::layout::empty_panel().expect("Grid::new");
    WinUiNode::new(element.cast().expect("Grid is a UIElement"), stretch_axis)
}

/// Composes a `Panel` whose measure/arrange runs the `WaterUI` `Layout`.
pub(crate) fn render_fixed_container<C: ChildView<WinUiRenderer>>(
    container: FixedContainer<Vec<C>>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let (layout, contents) = container.into_inner();
    let subviews = render_subviews(contents, env, renderer);
    let child_axes: Vec<StretchAxis> = subviews.iter().map(SubView::stretch_axis).collect();
    let stretch_axis = layout.stretch_axis(&child_axes);
    let panel = layout_panel(layout, subviews).expect("layout panel");
    WinUiNode::new(panel.cast().expect("Panel is a UIElement"), stretch_axis)
}

/// Materializes the lazy collection eagerly into a layout panel.
///
/// True view-materialization-on-demand needs `ItemsRepeater` with an
/// `IElementFactory` backed by the `AnyViews` store; the composed
/// `Panel` + `Layout` path is used first so that correctness is
/// established before virtualization.
pub(crate) fn render_lazy_container<C: ChildView<WinUiRenderer>>(
    container: LazyContainer<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let (layout, contents) = container.into_inner();
    let views = materialize_views(&contents);
    let subviews = render_subviews(views, env, renderer);
    let child_axes: Vec<StretchAxis> = subviews.iter().map(SubView::stretch_axis).collect();
    let stretch_axis = layout.stretch_axis(&child_axes);
    let panel = layout_panel(layout, subviews).expect("layout panel");
    WinUiNode::new(panel.cast().expect("Panel is a UIElement"), stretch_axis)
}

/// Renders a hairline separator as a 1-px `Border` using the `WinUI` theme's
/// divider brush.
pub(crate) fn render_divider(
    divider: Divider,
    _env: &Environment,
    _renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = divider.stretch_axis();
    let border = Border::new().expect("Border::new");
    framework(&border.cast().expect("Border is a UIElement"))
        .SetHeight(1.0)
        .expect("FrameworkElement::SetHeight");
    // `DividerStrokeColorDefaultBrush` is defined by the WinUI theme
    // resources; fall back to a neutral gray if lookup fails at runtime.
    let brush = theme_resource_brush("DividerStrokeColorDefaultBrush")
        .or_else(|| theme_resource_brush("TextFillColorTertiaryBrush"));
    if let Some(brush) = brush {
        border.SetBackground(&brush).expect("Border::SetBackground");
    }
    WinUiNode::new(border.cast().expect("Border is a UIElement"), stretch_axis)
}

/// Looks up a `Brush` theme resource on the current `Application`.
fn theme_resource_brush(key: &str) -> Option<Brush> {
    let app = Application::Current().ok()?;
    let resources = app.Resources().ok()?;
    let map = resources
        .cast::<windows_collections::IMap<windows_core::IInspectable, windows_core::IInspectable>>()
        .ok()?;
    // Resource keys are boxed strings; `PropertyValue::CreateString` boxes.
    let key = PropertyValue::CreateString(key).ok()?;
    if !map.HasKey(&key).ok()? {
        return None;
    }
    map.Lookup(&key).ok()?.cast::<Brush>().ok()
}

/// Renders `ScrollViewer` with axis-dependent scrollbar visibility.
pub(crate) fn render_scroll<C: ChildView<WinUiRenderer>>(
    scroll: ScrollView<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = scroll.stretch_axis();
    let (axis, content, controller, offset) = scroll.into_inner().into_parts();

    let viewer = ScrollViewer::new().expect("ScrollViewer::new");
    let (h, v) = match axis {
        Axis::Horizontal => (ScrollBarVisibility::Auto, ScrollBarVisibility::Disabled),
        Axis::Vertical => (ScrollBarVisibility::Disabled, ScrollBarVisibility::Auto),
        Axis::All => (ScrollBarVisibility::Auto, ScrollBarVisibility::Auto),
        _ => panic!("unsupported scroll axis on the WinUI backend: {axis:?}"),
    };
    viewer
        .SetHorizontalScrollBarVisibility(h)
        .expect("ScrollViewer::SetHorizontalScrollBarVisibility");
    viewer
        .SetVerticalScrollBarVisibility(v)
        .expect("ScrollViewer::SetVerticalScrollBarVisibility");

    let content = content.realize(renderer, env, ()).into_element();
    viewer
        .cast::<ContentControl>()
        .expect("ScrollViewer is a ContentControl")
        .SetContent(&content)
        .expect("ContentControl::SetContent");

    if let Some(offset) = offset {
        install_offset_reporting(&viewer, &offset);
    }

    if let Some(controller) = controller {
        let queue = renderer.executor().queue().clone();
        let weak = viewer.downgrade().expect("ScrollViewer supports weak refs");
        let generation = controller.generation();
        let request = controller.request();
        let guard = generation.watch(move |_| {
            let request = request.snapshot();
            let ScrollTarget::Point(target) = *request.target() else {
                return;
            };
            let disable_animation = request.animation().is_none();
            let weak = weak.clone();
            let queue = queue.clone();
            enqueue_on_ui_thread(&queue, move || {
                if let Some(viewer) = weak.upgrade() {
                    apply_scroll_request(&viewer, axis, target, disable_animation);
                }
            });
        });
        let element: FrameworkElement = viewer.cast().expect("ScrollViewer is a FrameworkElement");
        store_watcher_guard(&element, guard);
        return WinUiNode::new(
            element.cast().expect("FrameworkElement is a UIElement"),
            stretch_axis,
        );
    }

    WinUiNode::new(
        viewer.cast().expect("ScrollViewer is a UIElement"),
        stretch_axis,
    )
}

/// `ScrollView::report_offset`: `HorizontalOffset`/`VerticalOffset` are the
/// content offset in points. `ViewChanging` covers the frames during a
/// manipulation and `ViewChanged` the settled value; writes happen on change
/// only.
fn install_offset_reporting(viewer: &ScrollViewer, offset: &Binding<Point>) {
    let last = Rc::new(Cell::new(current_offset(viewer)));
    offset.set(last.get());

    let weak = viewer.downgrade().expect("ScrollViewer supports weak refs");
    let offset_changing = offset.clone();
    let last_changing = Rc::clone(&last);
    let changing = viewer
        .ViewChanging(move |_, _| {
            if let Some(viewer) = weak.upgrade() {
                report_offset(&viewer, &offset_changing, &last_changing);
            }
        })
        .expect("ScrollViewer::ViewChanging");

    let weak = viewer.downgrade().expect("ScrollViewer supports weak refs");
    let offset_changed = offset.clone();
    let last_changed = Rc::clone(&last);
    let changed = viewer
        .ViewChanged(move |_, _| {
            if let Some(viewer) = weak.upgrade() {
                report_offset(&viewer, &offset_changed, &last_changed);
            }
        })
        .expect("ScrollViewer::ViewChanged");

    let element: FrameworkElement = viewer.cast().expect("ScrollViewer is a FrameworkElement");
    crate::util::store_event_revoker(&element, changing);
    crate::util::store_event_revoker(&element, changed);
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "WinUI offsets are f64 while WaterUI's offset point is f32"
)]
fn current_offset(viewer: &ScrollViewer) -> Point {
    Point::new(
        viewer.HorizontalOffset().unwrap_or_default() as f32,
        viewer.VerticalOffset().unwrap_or_default() as f32,
    )
}

fn report_offset(viewer: &ScrollViewer, offset: &Binding<Point>, last: &Cell<Point>) {
    let point = current_offset(viewer);
    if point != last.get() {
        last.set(point);
        offset.set(point);
    }
}

/// Applies a controller request: a request without an animation jumps, and
/// any animation plays the viewer's own animated scroll — the platform motion
/// `Animation::Default` names.
fn apply_scroll_request(viewer: &ScrollViewer, axis: Axis, target: Point, disable_animation: bool) {
    let horizontal = match axis {
        Axis::Horizontal | Axis::All => Some(f64::from(target.x)),
        Axis::Vertical => None,
        _ => panic!("unsupported scroll axis on the WinUI backend: {axis:?}"),
    };
    let vertical = match axis {
        Axis::Vertical | Axis::All => Some(f64::from(target.y)),
        Axis::Horizontal => None,
        _ => panic!("unsupported scroll axis on the WinUI backend: {axis:?}"),
    };
    let _ = viewer.ChangeViewWithOptionalAnimation(horizontal, vertical, None, disable_animation);
}
