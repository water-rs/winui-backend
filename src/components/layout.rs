//! Layout containers: spacer, fixed/lazy containers, divider, scroll view.

use std::cell::Cell;
use std::rc::Rc;

use nami::{Binding, Signal};
use waterui_backend_core::ChildView;
use waterui_controls::divider::Divider;
use waterui_core::id::Id;
use waterui_core::layout::{Point, StretchAxis, SubView};
use waterui_core::{Environment, NativeView as _};
use waterui_layout::container::{FixedContainer, LazyContainer};
use waterui_layout::pager::PagerConfig;
use waterui_layout::resizable_split::{ResizableSplitConfig, SplitDividerStyle, SplitOrientation};
use waterui_layout::scroll::{Axis, ScrollTarget, ScrollView};
use waterui_layout::spacer::Spacer;
use windows_core::Interface;

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::executor::enqueue_on_ui_thread;
use crate::layout::layout_panel;
use crate::renderer::WinUiRenderer;
use crate::util::{
    framework, materialize_views, render_subviews, store_event_revoker, store_watcher_guard,
    subscribe_then_get,
};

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

/// Renders a paged container showing the selected page and an optional page
/// indicator strip.
#[allow(clippy::too_many_lines)]
pub(crate) fn render_pager<C: ChildView<WinUiRenderer>>(
    config: PagerConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (selection, pages, show_page_indicator) = config.into_parts();

    let snapshot = pages.snapshot();
    let mut entries: Vec<(Id, UIElement)> = Vec::new();
    for index in snapshot.range() {
        let id = snapshot
            .get_id(index)
            .expect("AnyViewsSnapshot::range yields live ids");
        let view = snapshot
            .get_view(index)
            .expect("AnyViewsSnapshot::range yields live views");
        let element = view.realize(renderer, env, ()).into_element();
        entries.push((id, element));
    }

    let root = Grid::new().expect("Grid::new");
    let rows = crate::util::vector::<_, RowDefinition>(
        &root.RowDefinitions().expect("Grid::RowDefinitions"),
    );
    let content_row = RowDefinition::new().expect("RowDefinition::new");
    content_row
        .SetHeight(GridLength {
            value: 1.0,
            grid_unit_type: GridUnitType::Star,
        })
        .expect("RowDefinition::SetHeight");
    rows.Append(&content_row).expect("RowDefinitions::Append");

    let page_host = Grid::new().expect("Grid::new");
    let page_children = crate::util::children(&page_host);
    for (_, element) in &entries {
        page_children
            .Append(element)
            .expect("Grid::Children::Append");
    }
    let page_host_element: UIElement = page_host.cast().expect("Grid is a UIElement");
    Grid::SetRow(&framework(&page_host_element), 0).expect("Grid::SetRow");
    crate::util::children(&root)
        .Append(&page_host_element)
        .expect("Grid::Children::Append");

    let active_brush = theme_resource_brush("AccentFillColorDefaultBrush")
        .or_else(|| theme_resource_brush("TextFillColorPrimaryBrush"));
    let inactive_brush = theme_resource_brush("ControlStrongStrokeColorDefaultBrush")
        .or_else(|| theme_resource_brush("TextFillColorTertiaryBrush"));

    let mut dots: Vec<(Id, Border)> = Vec::new();
    let mut revokers = Vec::new();
    if show_page_indicator && entries.len() > 1 {
        let indicator_row = RowDefinition::new().expect("RowDefinition::new");
        indicator_row
            .SetHeight(GridLength {
                value: 1.0,
                grid_unit_type: GridUnitType::Auto,
            })
            .expect("RowDefinition::SetHeight");
        rows.Append(&indicator_row).expect("RowDefinitions::Append");

        let strip = StackPanel::new().expect("StackPanel::new");
        strip
            .SetOrientation(Orientation::Horizontal)
            .expect("StackPanel::SetOrientation");
        strip.SetSpacing(8.0).expect("StackPanel::SetSpacing");
        let strip_element: UIElement = strip.cast().expect("StackPanel is a UIElement");
        let strip_fe = framework(&strip_element);
        strip_fe
            .SetHorizontalAlignment(HorizontalAlignment::Center)
            .expect("SetHorizontalAlignment");
        strip_fe
            .SetMargin(Thickness {
                left: 0.0,
                top: 8.0,
                right: 0.0,
                bottom: 8.0,
            })
            .expect("SetMargin");
        Grid::SetRow(&strip_fe, 1).expect("Grid::SetRow");

        let strip_children = crate::util::children(&strip);
        for (id, _) in &entries {
            let dot = Border::new().expect("Border::new");
            let dot_element: UIElement = dot.cast().expect("Border is a UIElement");
            let dot_fe = framework(&dot_element);
            dot_fe.SetWidth(8.0).expect("SetWidth");
            dot_fe.SetHeight(8.0).expect("SetHeight");
            dot.SetCornerRadius(CornerRadius {
                top_left: 4.0,
                top_right: 4.0,
                bottom_right: 4.0,
                bottom_left: 4.0,
            })
            .expect("Border::SetCornerRadius");

            let selection_for_tap = selection.clone();
            let target_id = *id;
            revokers.push(
                dot_element
                    .Tapped(move |_sender, _args| {
                        if selection_for_tap.snapshot() != target_id {
                            selection_for_tap.set(target_id);
                        }
                    })
                    .expect("UIElement::Tapped"),
            );

            strip_children
                .Append(&dot_element)
                .expect("StackPanel::Children::Append");
            dots.push((*id, dot));
        }

        crate::util::children(&root)
            .Append(&strip_element)
            .expect("Grid::Children::Append");
    }

    let page_weaks: Vec<(Id, windows_core::Weak<UIElement>)> = entries
        .iter()
        .map(|(id, element)| (*id, element.downgrade().expect("UIElement weak ref")))
        .collect();
    let dot_weaks: Vec<(Id, windows_core::Weak<Border>)> = dots
        .iter()
        .map(|(id, dot)| (*id, dot.downgrade().expect("Border weak ref")))
        .collect();
    let apply_selection = Rc::new(move |selected: Id| {
        let has_match = page_weaks.iter().any(|(id, _)| *id == selected);
        for (index, (id, weak)) in page_weaks.iter().enumerate() {
            if let Some(element) = weak.upgrade() {
                let visible = if has_match {
                    *id == selected
                } else {
                    index == 0
                };
                element
                    .SetVisibility(if visible {
                        Visibility::Visible
                    } else {
                        Visibility::Collapsed
                    })
                    .expect("UIElement::SetVisibility");
            }
        }
        for (index, (id, weak)) in dot_weaks.iter().enumerate() {
            if let Some(dot) = weak.upgrade() {
                let is_active = if has_match {
                    *id == selected
                } else {
                    index == 0
                };
                let brush = if is_active {
                    active_brush.as_ref()
                } else {
                    inactive_brush.as_ref()
                };
                if let Some(brush) = brush {
                    dot.SetBackground(brush).expect("Border::SetBackground");
                }
            }
        }
    });

    let ui = renderer.ui_thread().clone();
    let apply_for_watch = Rc::clone(&apply_selection);
    let (initial, guard) = subscribe_then_get(&selection, move |ctx| {
        let next = ctx.into_value();
        let apply = Rc::clone(&apply_for_watch);
        ui.enqueue(move || apply(next));
    });
    apply_selection(initial);

    let root_element: UIElement = root.cast().expect("Grid is a UIElement");
    let root_fe = framework(&root_element);
    store_watcher_guard(&root_fe, guard);
    for revoker in revokers {
        store_event_revoker(&root_fe, revoker);
    }
    WinUiNode::new(root_element, stretch_axis)
}

/// Computes normalized positive star weights for `pane_count` panes from
/// cumulative divider fractions in `0.0..=1.0`.
fn split_pane_weights(pane_count: usize, dividers: &[f32]) -> Vec<f64> {
    if pane_count == 0 {
        return Vec::new();
    }
    if pane_count == 1 {
        return vec![1.0];
    }
    let total = f64::from(u32::try_from(pane_count).expect("pane count fits u32"));
    let min_step = 0.01_f64.min(0.5 / total);
    let mut weights = Vec::with_capacity(pane_count);
    let mut prev = 0.0_f64;
    for index in 0..(pane_count - 1) {
        let idx = f64::from(u32::try_from(index + 1).expect("index fits u32"));
        let remaining =
            f64::from(u32::try_from(pane_count - 1 - index).expect("remaining fits u32"));
        let default = idx / total;
        let raw = dividers
            .get(index)
            .copied()
            .filter(|value| value.is_finite())
            .map_or(default, f64::from);
        let pos = raw.clamp(
            prev + min_step,
            (1.0 - min_step * remaining).max(prev + min_step),
        );
        weights.push((pos - prev).max(min_step));
        prev = pos;
    }
    weights.push((1.0 - prev).max(min_step));
    weights
}

/// Renders a horizontal or vertical `ResizableSplit` as a `Grid` with
/// reactive star-weighted tracks and draggable dividers.
#[allow(clippy::too_many_lines)]
pub(crate) fn render_resizable_split<C: ChildView<WinUiRenderer>>(
    config: ResizableSplitConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (orientation, divider_style, dividers, panes) = config.into_parts();
    let pane_count = panes.len();
    if pane_count == 0 {
        let panel = crate::layout::empty_panel().expect("empty panel");
        return WinUiNode::new(panel.cast().expect("Grid is a UIElement"), stretch_axis);
    }

    let divider_thickness = match divider_style {
        SplitDividerStyle::Thick => 8.0,
        _ => 4.0,
    };
    let line_thickness = match divider_style {
        SplitDividerStyle::Thick => 2.0,
        _ => 1.0,
    };
    let divider_brush = theme_resource_brush("DividerStrokeColorDefaultBrush")
        .or_else(|| theme_resource_brush("TextFillColorTertiaryBrush"));

    let root = Grid::new().expect("Grid::new");
    let grid_children = crate::util::children(&root);
    let initial_weights = split_pane_weights(pane_count, &dividers.snapshot());
    let mut revokers = Vec::new();

    for (index, pane) in panes.into_iter().enumerate() {
        let pane_element = pane.content.realize(renderer, env, ()).into_element();
        let pane_fe = framework(&pane_element);
        let slot = i32::try_from(index * 2).expect("grid slot fits i32");
        let weight = initial_weights[index];

        match orientation {
            SplitOrientation::Horizontal => {
                let columns = crate::util::vector::<_, ColumnDefinition>(
                    &root.ColumnDefinitions().expect("Grid::ColumnDefinitions"),
                );
                let column = ColumnDefinition::new().expect("ColumnDefinition::new");
                column
                    .SetWidth(GridLength {
                        value: weight,
                        grid_unit_type: GridUnitType::Star,
                    })
                    .expect("ColumnDefinition::SetWidth");
                columns.Append(&column).expect("ColumnDefinitions::Append");
                if pane.min_size > 0.0 {
                    pane_fe
                        .SetMinWidth(f64::from(pane.min_size))
                        .expect("FrameworkElement::SetMinWidth");
                }
                Grid::SetColumn(&pane_fe, slot).expect("Grid::SetColumn");
            }
            SplitOrientation::Vertical => {
                let rows = crate::util::vector::<_, RowDefinition>(
                    &root.RowDefinitions().expect("Grid::RowDefinitions"),
                );
                let row = RowDefinition::new().expect("RowDefinition::new");
                row.SetHeight(GridLength {
                    value: weight,
                    grid_unit_type: GridUnitType::Star,
                })
                .expect("RowDefinition::SetHeight");
                rows.Append(&row).expect("RowDefinitions::Append");
                if pane.min_size > 0.0 {
                    pane_fe
                        .SetMinHeight(f64::from(pane.min_size))
                        .expect("FrameworkElement::SetMinHeight");
                }
                Grid::SetRow(&pane_fe, slot).expect("Grid::SetRow");
            }
        }
        grid_children
            .Append(&pane_element)
            .expect("Grid::Children::Append");

        if index + 1 < pane_count {
            let divider_slot = i32::try_from(index * 2 + 1).expect("grid slot fits i32");
            let handle = Border::new().expect("Border::new");
            let transparent = SolidColorBrush::new().expect("SolidColorBrush::new");
            transparent
                .SetColor(Color {
                    a: 0,
                    r: 0,
                    g: 0,
                    b: 0,
                })
                .expect("SolidColorBrush::SetColor");
            handle
                .SetBackground(&transparent)
                .expect("Border::SetBackground");

            let line = Border::new().expect("Border::new");
            let line_element: UIElement = line.cast().expect("Border is a UIElement");
            let line_fe = framework(&line_element);
            if let Some(brush) = divider_brush.as_ref() {
                line.SetBackground(brush).expect("Border::SetBackground");
            }

            let handle_element: UIElement = handle.cast().expect("Border is a UIElement");
            let handle_fe = framework(&handle_element);
            match orientation {
                SplitOrientation::Horizontal => {
                    let columns = crate::util::vector::<_, ColumnDefinition>(
                        &root.ColumnDefinitions().expect("Grid::ColumnDefinitions"),
                    );
                    let column = ColumnDefinition::new().expect("ColumnDefinition::new");
                    column
                        .SetWidth(GridLength {
                            value: divider_thickness,
                            grid_unit_type: GridUnitType::Pixel,
                        })
                        .expect("ColumnDefinition::SetWidth");
                    columns.Append(&column).expect("ColumnDefinitions::Append");
                    line_fe.SetWidth(line_thickness).expect("SetWidth");
                    line_fe
                        .SetHorizontalAlignment(HorizontalAlignment::Center)
                        .expect("SetHorizontalAlignment");
                    Grid::SetColumn(&handle_fe, divider_slot).expect("Grid::SetColumn");
                }
                SplitOrientation::Vertical => {
                    let rows = crate::util::vector::<_, RowDefinition>(
                        &root.RowDefinitions().expect("Grid::RowDefinitions"),
                    );
                    let row = RowDefinition::new().expect("RowDefinition::new");
                    row.SetHeight(GridLength {
                        value: divider_thickness,
                        grid_unit_type: GridUnitType::Pixel,
                    })
                    .expect("RowDefinition::SetHeight");
                    rows.Append(&row).expect("RowDefinitions::Append");
                    line_fe.SetHeight(line_thickness).expect("SetHeight");
                    line_fe
                        .SetVerticalAlignment(VerticalAlignment::Center)
                        .expect("SetVerticalAlignment");
                    Grid::SetRow(&handle_fe, divider_slot).expect("Grid::SetRow");
                }
            }

            handle.SetChild(&line_element).expect("Border::SetChild");
            let cursor_shape = match orientation {
                SplitOrientation::Horizontal => InputSystemCursorShape::SizeWestEast,
                SplitOrientation::Vertical => InputSystemCursorShape::SizeNorthSouth,
            };
            let cursor =
                InputSystemCursor::Create(cursor_shape).expect("InputSystemCursor::Create");
            handle_element
                .cast::<IUIElementProtected>()
                .expect("IUIElementProtected")
                .SetProtectedCursor(&cursor)
                .expect("IUIElementProtected::SetProtectedCursor");

            let dragging = Rc::new(Cell::new(false));
            let dragging_press = Rc::clone(&dragging);
            revokers.push(
                handle_element
                    .PointerPressed(move |sender, args| {
                        let element: UIElement = sender
                            .ok()
                            .expect("PointerPressed sender")
                            .cast()
                            .expect("UIElement");
                        let args = args.ok().expect("PointerPressed args");
                        let _ = element.CapturePointer(
                            &args.Pointer().expect("PointerRoutedEventArgs::Pointer"),
                        );
                        dragging_press.set(true);
                        let _ = args.SetHandled(true);
                    })
                    .expect("UIElement::PointerPressed"),
            );

            let dragging_move = Rc::clone(&dragging);
            let root_weak = root.downgrade().expect("Grid weak ref");
            let dividers_for_drag = dividers.clone();
            revokers.push(
                handle_element
                    .PointerMoved(move |_sender, args| {
                        if !dragging_move.get() {
                            return;
                        }
                        let Some(grid) = root_weak.upgrade() else {
                            return;
                        };
                        let grid_element: UIElement = grid.cast().expect("Grid is a UIElement");
                        let grid_fe = framework(&grid_element);
                        let total_extent = match orientation {
                            SplitOrientation::Horizontal => grid_fe.ActualWidth().unwrap_or(0.0),
                            SplitOrientation::Vertical => grid_fe.ActualHeight().unwrap_or(0.0),
                        };
                        if total_extent <= 0.0 {
                            return;
                        }
                        let args = args.ok().expect("PointerMoved args");
                        let position = args
                            .GetCurrentPoint(&grid_element)
                            .expect("GetCurrentPoint")
                            .Position()
                            .expect("Position");
                        let coord = match orientation {
                            SplitOrientation::Horizontal => f64::from(position.x),
                            SplitOrientation::Vertical => f64::from(position.y),
                        };
                        #[allow(
                            clippy::cast_possible_truncation,
                            reason = "normalized split divider fractions are f32 in 0.0..=1.0"
                        )]
                        let fraction = (coord / total_extent).clamp(0.0, 1.0) as f32;
                        let mut next = dividers_for_drag.snapshot();
                        if next.len() < pane_count - 1 {
                            let weights = split_pane_weights(pane_count, &next);
                            let mut acc = 0.0_f64;
                            next.clear();
                            for weight in weights.iter().take(pane_count - 1) {
                                acc += *weight;
                                #[allow(
                                    clippy::cast_possible_truncation,
                                    reason = "normalized split divider fractions are f32"
                                )]
                                next.push(acc as f32);
                            }
                        }
                        let lower = if index > 0 {
                            next[index - 1] + 0.02
                        } else {
                            0.02
                        };
                        let upper = if index + 1 < next.len() {
                            next[index + 1] - 0.02
                        } else {
                            0.98
                        };
                        next[index] = fraction.clamp(lower, upper.max(lower));
                        dividers_for_drag.set(next);
                        let _ = args.SetHandled(true);
                    })
                    .expect("UIElement::PointerMoved"),
            );

            let dragging_release = Rc::clone(&dragging);
            revokers.push(
                handle_element
                    .PointerReleased(move |sender, args| {
                        if dragging_release.replace(false) {
                            let element: UIElement = sender
                                .ok()
                                .expect("PointerReleased sender")
                                .cast()
                                .expect("UIElement");
                            let args = args.ok().expect("PointerReleased args");
                            let _ = element.ReleasePointerCapture(
                                &args.Pointer().expect("PointerRoutedEventArgs::Pointer"),
                            );
                            let _ = args.SetHandled(true);
                        }
                    })
                    .expect("UIElement::PointerReleased"),
            );

            grid_children
                .Append(&handle_element)
                .expect("Grid::Children::Append");
        }
    }

    let root_weak = root.downgrade().expect("Grid weak ref");
    let ui = renderer.ui_thread().clone();
    let (_, guard) = subscribe_then_get(&dividers, move |ctx| {
        let next = ctx.into_value();
        let root_weak = root_weak.clone();
        ui.enqueue(move || {
            let Some(grid) = root_weak.upgrade() else {
                return;
            };
            let weights = split_pane_weights(pane_count, &next);
            match orientation {
                SplitOrientation::Horizontal => {
                    let columns = crate::util::vector::<_, ColumnDefinition>(
                        &grid.ColumnDefinitions().expect("Grid::ColumnDefinitions"),
                    );
                    for (index, weight) in weights.into_iter().enumerate() {
                        let slot = u32::try_from(index * 2).expect("slot fits u32");
                        columns
                            .GetAt(slot)
                            .expect("ColumnDefinitions::GetAt")
                            .SetWidth(GridLength {
                                value: weight,
                                grid_unit_type: GridUnitType::Star,
                            })
                            .expect("ColumnDefinition::SetWidth");
                    }
                }
                SplitOrientation::Vertical => {
                    let rows = crate::util::vector::<_, RowDefinition>(
                        &grid.RowDefinitions().expect("Grid::RowDefinitions"),
                    );
                    for (index, weight) in weights.into_iter().enumerate() {
                        let slot = u32::try_from(index * 2).expect("slot fits u32");
                        rows.GetAt(slot)
                            .expect("RowDefinitions::GetAt")
                            .SetHeight(GridLength {
                                value: weight,
                                grid_unit_type: GridUnitType::Star,
                            })
                            .expect("RowDefinition::SetHeight");
                    }
                }
            }
        });
    });

    let root_element: UIElement = root.cast().expect("Grid is a UIElement");
    let root_fe = framework(&root_element);
    store_watcher_guard(&root_fe, guard);
    for revoker in revokers {
        store_event_revoker(&root_fe, revoker);
    }
    WinUiNode::new(root_element, stretch_axis)
}
