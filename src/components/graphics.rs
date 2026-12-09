//! Graphics views: colors, gradients, and shapes.

use waterui_core::{Environment, NativeView as _};
use waterui_graphics::Gradient;
use waterui_graphics::backend::draw::{
    ColorStop, Extend, Interpolation, Paint, RadialGradient, kurbo,
};
use waterui_graphics::color::Color;
use waterui_shape::{PathCommand, ResolvedShape};
use windows_core::Interface;

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::executor::enqueue_on_ui_thread;
use crate::renderer::WinUiRenderer;
use crate::util::{solid_brush, store_watcher_guard, subscribe_then_get};

/// A filled `Border` is the color swatch; stretch is `Both` by contract.
fn color_swatch() -> Border {
    Border::new().expect("Border::new")
}

/// Fills a `Border` with the resolved color, re-resolving on theme or signal
/// change.
pub(crate) fn render_color(
    color: &Color,
    env: &Environment,
    renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = color.stretch_axis();
    let resolved = color.resolve(env);
    let swatch = color_swatch();
    let queue = renderer.executor().queue().clone();
    let weak = swatch.downgrade().expect("Border supports weak refs");
    let (initial, guard) = subscribe_then_get(&resolved, move |ctx| {
        let color = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(swatch) = weak.upgrade() {
                swatch
                    .SetBackground(&solid_brush(&color).expect("SolidColorBrush"))
                    .expect("Border::SetBackground");
            }
        });
    });
    swatch
        .SetBackground(&solid_brush(&initial).expect("SolidColorBrush"))
        .expect("Border::SetBackground");
    let element: FrameworkElement = swatch.cast().expect("Border is a FrameworkElement");
    store_watcher_guard(&element, guard);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Fills a `Border` with a `LinearGradientBrush` or `RadialGradientBrush`,
/// re-resolving when stops or theme colors change.
///
/// Sweep and mesh gradients have no `WinUI` brush realization; they panic
/// rather than silently degrading.
pub(crate) fn render_gradient(
    gradient: &Gradient,
    env: &Environment,
    renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = gradient.stretch_axis();
    let resolved = gradient.resolve(env);
    let swatch = color_swatch();
    let element: FrameworkElement = swatch.cast().expect("Border is a FrameworkElement");
    let queue = renderer.executor().queue().clone();
    let weak = swatch.downgrade().expect("Border supports weak refs");
    let (initial, guard) = subscribe_then_get(&resolved, move |ctx| {
        let paint = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(swatch) = weak.upgrade() {
                let target: FrameworkElement = swatch.cast().expect("Border is a FrameworkElement");
                let brush = paint_to_brush(&paint, &target);
                swatch.SetBackground(&brush).expect("Border::SetBackground");
            }
        });
    });
    let brush = paint_to_brush(&initial, &element);
    swatch.SetBackground(&brush).expect("Border::SetBackground");
    store_watcher_guard(&element, guard);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Converts a Cherenkov [`Paint`] into a `WinUI` [`Brush`] bound to `target`.
#[allow(
    clippy::cast_possible_truncation,
    reason = "normalized gradient coordinates fit f32"
)]
fn paint_to_brush(paint: &Paint, target: &FrameworkElement) -> Brush {
    match paint {
        Paint::Solid(color) => solid_brush(color)
            .expect("SolidColorBrush")
            .cast()
            .expect("SolidColorBrush is a Brush"),
        Paint::Linear(linear) => {
            let brush = LinearGradientBrush::new().expect("LinearGradientBrush::new");
            brush
                .SetStartPoint(Point {
                    x: linear.start.x as f32,
                    y: linear.start.y as f32,
                })
                .expect("LinearGradientBrush::SetStartPoint");
            brush
                .SetEndPoint(Point {
                    x: linear.end.x as f32,
                    y: linear.end.y as f32,
                })
                .expect("LinearGradientBrush::SetEndPoint");
            let gradient_brush = brush
                .cast::<IGradientBrush>()
                .expect("LinearGradientBrush is an IGradientBrush");
            gradient_brush
                .SetColorInterpolationMode(color_interpolation_mode(linear.interpolation))
                .expect("IGradientBrush::SetColorInterpolationMode");
            gradient_brush
                .SetSpreadMethod(spread_method(linear.extend))
                .expect("IGradientBrush::SetSpreadMethod");
            append_gradient_stops(
                &gradient_brush
                    .GradientStops()
                    .expect("IGradientBrush::GradientStops"),
                &linear.stops,
            );
            brush.cast().expect("LinearGradientBrush is a Brush")
        }
        Paint::Radial(radial) => radial_brush(radial, target),
        Paint::Sweep(_) | Paint::Mesh(_) => {
            panic!("sweep and mesh gradients have no WinUI brush realization")
        }
        _ => panic!("unsupported Paint variant on the WinUI backend"),
    }
}

/// A `RadialGradientBrush` filling `element`, kept circular as it resizes.
fn radial_brush(radial: &RadialGradient, element: &FrameworkElement) -> Brush {
    // `Gradient::radial` always produces equal centres; the WinUI
    // brush has a single centre.
    assert!(
        radial.start_center == radial.end_center,
        "a radial gradient's centres must coincide"
    );
    let brush = RadialGradientBrush::new().expect("RadialGradientBrush::new");
    // A unit-space radius is a circle whose size depends on the
    // box's shorter side; relative mapping scales each axis by its
    // own side and stretches it into an ellipse.
    brush
        .SetMappingMode(BrushMappingMode::Absolute)
        .expect("RadialGradientBrush::SetMappingMode");
    brush
        .SetInterpolationSpace(interpolation_space(radial.interpolation))
        .expect("RadialGradientBrush::SetInterpolationSpace");
    brush
        .SetSpreadMethod(spread_method(radial.extend))
        .expect("RadialGradientBrush::SetSpreadMethod");
    // The brush radius is the outer of the two circles
    // (`Gradient::radial` allows `start_radius > end_radius`).
    let radius = radial.start_radius.max(radial.end_radius);
    let center = radial.start_center;
    place_radial_brush(
        &brush,
        center,
        radius,
        element
            .ActualWidth()
            .expect("FrameworkElement::ActualWidth"),
        element
            .ActualHeight()
            .expect("FrameworkElement::ActualHeight"),
    );
    let resized = brush.clone();
    // The handler captures only the brush, so the element can own the
    // registration outright. `into_token` drops the revoker's strong
    // reference to the element without revoking; storing the revoker in the
    // element's own attachments (or `forget`, which leaks that reference)
    // would keep the swatch and its brush alive forever.
    element
        .SizeChanged(move |_sender, args| {
            let size = args
                .ok()
                .expect("SizeChanged carries SizeChangedEventArgs")
                .NewSize()
                .expect("SizeChangedEventArgs::NewSize");
            place_radial_brush(
                &resized,
                center,
                radius,
                f64::from(size.width),
                f64::from(size.height),
            );
        })
        .expect("FrameworkElement::SizeChanged")
        .into_token();
    append_gradient_stops(
        &brush
            .cast::<IRadialGradientBrush>()
            .expect("RadialGradientBrush is an IRadialGradientBrush")
            .GradientStops()
            .expect("IRadialGradientBrush::GradientStops"),
        &radial_stops(radial),
    );
    brush.cast().expect("RadialGradientBrush is a Brush")
}

/// Places the unit-space circle at `center` with `radius` onto a
/// `width` x `height` box, in the brush's absolute units.
fn place_radial_brush(
    brush: &RadialGradientBrush,
    center: kurbo::Point,
    radius: f64,
    width: f64,
    height: f64,
) {
    let (center, radius) = radial_geometry(center, radius, width, height);
    brush
        .SetCenter(center)
        .expect("RadialGradientBrush::SetCenter");
    brush
        .SetGradientOrigin(center)
        .expect("RadialGradientBrush::SetGradientOrigin");
    brush
        .SetRadiusX(radius)
        .expect("RadialGradientBrush::SetRadiusX");
    brush
        .SetRadiusY(radius)
        .expect("RadialGradientBrush::SetRadiusY");
}

/// A unit-space radius `r` is a circle of `r * min(width, height)` points
/// (`0.5` reaches the nearer edge from the centre), centred at the unit-space
/// centre mapped onto the box.
#[expect(
    clippy::cast_possible_truncation,
    reason = "WinRT points are f32; box coordinates fit"
)]
fn radial_geometry(center: kurbo::Point, radius: f64, width: f64, height: f64) -> (Point, f64) {
    let center = Point {
        x: (center.x * width) as f32,
        y: (center.y * height) as f32,
    };
    (center, radius * width.min(height))
}

/// Remaps a radial gradient's stops onto the `RadialGradientBrush` ramp, in
/// ascending offset order.
///
/// The brush ramp runs from the centre (offset 0) to the outer radius `R`
/// (offset 1), so radial offset `o` in `[r0, r1]` becomes brush offset
/// `(r0 + o * (r1 - r0)) / R`, the identity when `r0 = 0`.
///
/// # Panics
/// On `Extend::Repeat` or `Extend::Reflect` when the smaller radius is above
/// 0: the brush repeats its ramp over `[0, R]` from the centre, while the
/// gradient repeats over `[r0, r1]`, so both the period and the phase would
/// be wrong. Also when the stops do not ascend by offset, the
/// `RadialGradient` contract.
#[expect(
    clippy::cast_possible_truncation,
    reason = "normalized gradient offsets fit f32"
)]
fn radial_stops(radial: &RadialGradient) -> Vec<ColorStop> {
    let inner = radial.start_radius.min(radial.end_radius);
    assert!(
        !(matches!(radial.extend, Extend::Repeat | Extend::Reflect) && inner > 0.0),
        "radial gradient extend mode `{:?}` with a smaller radius of {inner} has no WinUI realization: WinUI's RadialGradientBrush repeats from the centre, not from the inner circle",
        radial.extend
    );
    assert!(
        radial.stops.is_sorted_by(|a, b| a.offset <= b.offset),
        "a radial gradient's stops must ascend by offset"
    );
    let radius = radial.start_radius.max(radial.end_radius);
    let span = radial.end_radius - radial.start_radius;
    let mut stops: Vec<ColorStop> = radial
        .stops
        .iter()
        .map(|stop| ColorStop {
            offset: ((radial.start_radius + f64::from(stop.offset) * span) / radius) as f32,
            ..*stop
        })
        .collect();
    // A shrinking ramp (`r0 > r1`) maps ascending stops to descending
    // offsets. Reversing rather than sorting keeps coincident (hard) stops
    // in the order that puts each colour on its own side of the edge.
    if span < 0.0 {
        stops.reverse();
    }
    stops
}

/// `LinearGradientBrush` interpolates in gamma-encoded sRGB unless told
/// otherwise; `ScRgbLinearInterpolation` is the linear working space, exact
/// only for sRGB-in-gamut stops: `working_color_to_winui` clips wider-gamut
/// (e.g. Display P3) stops to 8-bit sRGB.
const fn color_interpolation_mode(interpolation: Interpolation) -> ColorInterpolationMode {
    match interpolation {
        Interpolation::Working => ColorInterpolationMode::ScRgbLinearInterpolation,
        Interpolation::SrgbEncoded => ColorInterpolationMode::SRgbLinearInterpolation,
    }
}

/// `RadialGradientBrush` is a composition brush: its interpolation space is a
/// `CompositionColorSpace`, not the `GradientBrush` `ColorInterpolationMode`.
const fn interpolation_space(interpolation: Interpolation) -> CompositionColorSpace {
    match interpolation {
        Interpolation::Working => CompositionColorSpace::RgbLinear,
        Interpolation::SrgbEncoded => CompositionColorSpace::Rgb,
    }
}

/// # Panics
/// On [`Extend::None`]: a `WinUI` gradient brush always paints past its
/// range, so it cannot be transparent there.
fn spread_method(extend: Extend) -> GradientSpreadMethod {
    match extend {
        Extend::Pad => GradientSpreadMethod::Pad,
        Extend::Repeat => GradientSpreadMethod::Repeat,
        Extend::Reflect => GradientSpreadMethod::Reflect,
        Extend::None => panic!(
            "gradient extend mode `Extend::None` (transparent outside the range) has no WinUI GradientSpreadMethod"
        ),
    }
}

/// `GradientStops` is `GradientStopCollection` on `IGradientBrush` but
/// `IObservableVector<GradientStop>` on `IRadialGradientBrush`; both are
/// `IVector<GradientStop>` at the ABI.
fn append_gradient_stops<C: Interface>(stops: &C, gradient_stops: &[ColorStop]) {
    let vector = crate::util::vector::<_, GradientStop>(stops);
    for stop in gradient_stops {
        let native = GradientStop::new().expect("GradientStop::new");
        native
            .SetOffset(f64::from(stop.offset))
            .expect("GradientStop::SetOffset");
        native
            .SetColor(crate::util::working_color_to_winui(&stop.color))
            .expect("GradientStop::SetColor");
        vector
            .Append(&native)
            .expect("GradientStopCollection::Append");
    }
}

/// Renders a `Path` from the resolved shape's command list.
pub(crate) fn render_shape(
    shape: &ResolvedShape,
    _env: &Environment,
    renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = shape.stretch_axis();
    let path = Path::new().expect("Path::new");
    // Fill/stretch live on `IShape`; `SetData` is `IPath` (deref target).
    let shape_el = path.cast::<IShape>().expect("Path is a Shape");
    shape_el
        .SetStretch(Stretch::Fill)
        .expect("IShape::SetStretch");

    let geometry = build_path_geometry(&shape);
    path.SetData(&geometry).expect("Path::SetData");

    let element: FrameworkElement = path.cast().expect("Path is a FrameworkElement");
    let queue = renderer.executor().queue().clone();
    let weak = path.downgrade().expect("Path supports weak refs");
    let (initial, guard) = subscribe_then_get(shape.fill(), move |ctx| {
        let paint = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(path) = weak.upgrade() {
                let target: FrameworkElement = path.cast().expect("Path is a FrameworkElement");
                let brush = paint_to_brush(&paint, &target);
                path.cast::<IShape>()
                    .expect("Path is a Shape")
                    .SetFill(&brush)
                    .expect("IShape::SetFill");
            }
        });
    });
    let brush = paint_to_brush(&initial, &element);
    shape_el.SetFill(&brush).expect("IShape::SetFill");

    store_watcher_guard(&element, guard);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Builds a `PathGeometry` from `WaterUI` path commands.
///
/// `WaterUI` path coordinates are normalized to the shape's bounds (0.0–1.0);
/// the `Path` is stretched to `Fill`, so the geometry is emitted in the unit
/// square and XAML scales it to the arranged size.
///
/// The translation mirrors the Direct2D clip recorder in [`crate::d2d`]: each
/// `MoveTo` ends the current figure and opens a new one, segment commands
/// with no open figure implicitly start one at the origin, and
/// center-parametrized `Arc` commands become endpoint-parametrized
/// `ArcSegment`s — an open figure gets a connector line to the arc's
/// parametric start (the `CGPath` behavior the Apple backend follows), while
/// a sweep of a full turn or more is emitted as two semicircle arcs since an
/// endpoint arc cannot express a complete ellipse.
#[allow(clippy::too_many_lines)] // one branch per `PathCommand`
fn build_path_geometry(shape: &ResolvedShape) -> PathGeometry {
    let geometry = PathGeometry::new().expect("PathGeometry::new");
    let figures =
        crate::util::vector::<_, PathFigure>(&geometry.Figures().expect("PathGeometry::Figures"));

    let mut figure = PathFigure::new().expect("PathFigure::new");
    let mut segments =
        crate::util::vector::<_, PathSegment>(&figure.Segments().expect("PathFigure::Segments"));
    let mut figure_open = false;
    let mut figure_start = Point { x: 0.0, y: 0.0 };
    let mut current = Point { x: 0.0, y: 0.0 };

    macro_rules! ensure_figure {
        () => {
            if !figure_open {
                figure
                    .SetStartPoint(current)
                    .expect("PathFigure::SetStartPoint");
                figure_start = current;
                figure_open = true;
            }
        };
    }
    macro_rules! push_segment {
        ($segment:expr) => {
            segments
                .Append(&$segment.cast::<PathSegment>().expect("PathSegment"))
                .expect("PathSegmentCollection::Append")
        };
    }

    for command in shape.commands() {
        match *command {
            PathCommand::MoveTo { x, y } => {
                if figure_open {
                    figures
                        .Append(&figure)
                        .expect("PathFigureCollection::Append");
                    figure = PathFigure::new().expect("PathFigure::new");
                    segments = crate::util::vector::<_, PathSegment>(
                        &figure.Segments().expect("PathFigure::Segments"),
                    );
                }
                figure
                    .SetStartPoint(Point { x, y })
                    .expect("PathFigure::SetStartPoint");
                figure_start = Point { x, y };
                current = Point { x, y };
                figure_open = true;
            }
            PathCommand::LineTo { x, y } => {
                ensure_figure!();
                let segment = LineSegment::new().expect("LineSegment::new");
                segment
                    .SetPoint(Point { x, y })
                    .expect("LineSegment::SetPoint");
                push_segment!(segment);
                current = Point { x, y };
            }
            PathCommand::QuadTo { cx, cy, x, y } => {
                ensure_figure!();
                let segment = QuadraticBezierSegment::new().expect("QuadraticBezierSegment::new");
                segment
                    .SetPoint1(Point { x: cx, y: cy })
                    .expect("QuadraticBezierSegment::SetPoint1");
                segment
                    .SetPoint2(Point { x, y })
                    .expect("QuadraticBezierSegment::SetPoint2");
                push_segment!(segment);
                current = Point { x, y };
            }
            PathCommand::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                ensure_figure!();
                let segment = BezierSegment::new().expect("BezierSegment::new");
                segment
                    .SetPoint1(Point { x: c1x, y: c1y })
                    .expect("BezierSegment::SetPoint1");
                segment
                    .SetPoint2(Point { x: c2x, y: c2y })
                    .expect("BezierSegment::SetPoint2");
                segment
                    .SetPoint3(Point { x, y })
                    .expect("BezierSegment::SetPoint3");
                push_segment!(segment);
                current = Point { x, y };
            }
            PathCommand::Arc {
                cx,
                cy,
                rx,
                ry,
                start,
                sweep,
            } => {
                let start = start.to_radians();
                let sweep = sweep.to_radians();
                let at = |angle: f32| Point {
                    x: cx + rx * angle.cos(),
                    y: cy + ry * angle.sin(),
                };
                let arc_start = at(start);
                if figure_open {
                    if current != arc_start {
                        let connector = LineSegment::new().expect("LineSegment::new");
                        connector
                            .SetPoint(arc_start)
                            .expect("LineSegment::SetPoint");
                        push_segment!(connector);
                    }
                } else {
                    figure
                        .SetStartPoint(arc_start)
                        .expect("PathFigure::SetStartPoint");
                    figure_start = arc_start;
                    figure_open = true;
                }
                let direction = if sweep >= 0.0 {
                    SweepDirection::Clockwise
                } else {
                    SweepDirection::Counterclockwise
                };
                let push_arc = |end: Point, is_large: bool| {
                    let segment = ArcSegment::new().expect("ArcSegment::new");
                    segment.SetPoint(end).expect("ArcSegment::SetPoint");
                    segment
                        .SetSize(Size {
                            width: rx,
                            height: ry,
                        })
                        .expect("ArcSegment::SetSize");
                    segment
                        .SetIsLargeArc(is_large)
                        .expect("ArcSegment::SetIsLargeArc");
                    segment
                        .SetSweepDirection(direction)
                        .expect("ArcSegment::SetSweepDirection");
                    push_segment!(segment);
                };
                if sweep.abs() >= 2.0 * core::f32::consts::PI {
                    push_arc(at(start + core::f32::consts::PI), false);
                    push_arc(arc_start, false);
                    figure.SetIsClosed(true).expect("PathFigure::SetIsClosed");
                    current = arc_start;
                } else {
                    let end = at(start + sweep);
                    push_arc(end, sweep.abs() > core::f32::consts::PI);
                    current = end;
                }
            }
            PathCommand::Close => {
                if figure_open {
                    figure.SetIsClosed(true).expect("PathFigure::SetIsClosed");
                    current = figure_start;
                }
            }
        }
    }
    if figure_open {
        figures
            .Append(&figure)
            .expect("PathFigureCollection::Append");
    }
    geometry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "WinUI's RadialGradientBrush repeats from the centre")]
    fn radial_repeat_with_a_nonzero_smaller_radius_panics() {
        let radial =
            RadialGradient::two_point((0.5, 0.5), 0.2, (0.5, 0.5), 0.5).extend(Extend::Repeat);
        radial_stops(&radial);
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn radial_radius_is_a_circle_on_the_shorter_side_of_a_non_square_box() {
        let (center, radius) = radial_geometry(kurbo::Point::new(0.5, 0.5), 0.5, 200.0, 100.0);
        assert_close(f64::from(center.x), 100.0);
        assert_close(f64::from(center.y), 50.0);
        assert_close(radius, 50.0);

        let (center, radius) = radial_geometry(kurbo::Point::new(0.25, 0.75), 0.25, 120.0, 300.0);
        assert_close(f64::from(center.x), 30.0);
        assert_close(f64::from(center.y), 225.0);
        assert_close(radius, 30.0);
    }
}
