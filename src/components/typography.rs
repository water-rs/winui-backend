//! Text rendering: `StyledStr` chunks become `TextBlock` inline runs.

use std::num::NonZeroUsize;

use nami::Signal;
use waterui_core::layout::HorizontalAlignment;
use waterui_core::{Environment, NativeView as _};
use waterui_text::TextConfig;
use waterui_text::font::{FontWeight as WaterUiFontWeight, ResolvedFont};
use waterui_text::styled::{Style, StyledStr};
use windows_core::Interface;

use crate::bindings::FontWeight as WinUiFontWeight;
#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::executor::enqueue_on_ui_thread;
use crate::renderer::WinUiRenderer;
use crate::util::{framework, solid_brush, store_watcher_guards};

/// Renders `TextConfig` as a `TextBlock` with per-run styling.
pub(crate) fn render_text(
    config: TextConfig,
    env: &Environment,
    renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (content, paragraph_alignment, line_limit, _selectable) = config.into_parts();
    let block = TextBlock::new().expect("TextBlock::new");
    block
        .SetTextWrapping(TextWrapping::WrapWholeWords)
        .expect("TextBlock::SetTextWrapping");

    apply_line_limit(&block, line_limit.snapshot());

    let ui = renderer.ui_thread().clone();

    // Content updates rebuild the inline runs.
    let weak = block.downgrade().expect("TextBlock supports weak refs");
    let env_for_watch = env.clone();
    let alignment_signal = paragraph_alignment.clone();
    let content_guard = content.watch(move |ctx| {
        let content = ctx.into_value();
        let weak = weak.clone();
        let ui = ui.clone();
        let env = env_for_watch.clone();
        let alignment = alignment_signal.snapshot();
        ui.enqueue(move || {
            if let Some(block) = weak.upgrade() {
                apply_styled_content(&block, &content, alignment, &env);
            }
        });
    });

    apply_styled_content(
        &block,
        &content.snapshot(),
        paragraph_alignment.snapshot(),
        env,
    );

    // Alignment updates retarget `TextAlignment`.
    let queue = renderer.executor().queue().clone();
    let weak = block.downgrade().expect("TextBlock supports weak refs");
    let alignment_guard = paragraph_alignment.watch(move |ctx| {
        let alignment = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(block) = weak.upgrade() {
                block
                    .SetTextAlignment(text_alignment(alignment))
                    .expect("TextBlock::SetTextAlignment");
            }
        });
    });

    // Line-limit updates retarget `MaxLines` / `TextTrimming`.
    let queue = renderer.executor().queue().clone();
    let weak = block.downgrade().expect("TextBlock supports weak refs");
    let line_limit_guard = line_limit.watch(move |ctx| {
        let limit = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(block) = weak.upgrade() {
                apply_line_limit(&block, limit);
            }
        });
    });

    let element: UIElement = block.cast().expect("TextBlock is a UIElement");
    store_watcher_guards(
        &framework(&element),
        [content_guard, alignment_guard, line_limit_guard],
    );
    WinUiNode::new(element, stretch_axis)
}

fn apply_line_limit(block: &TextBlock, limit: Option<NonZeroUsize>) {
    if let Some(limit) = limit {
        block
            .SetMaxLines(i32::try_from(limit.get()).unwrap_or(i32::MAX))
            .expect("TextBlock::SetMaxLines");
        block
            .SetTextTrimming(TextTrimming::CharacterEllipsis)
            .expect("TextBlock::SetTextTrimming");
    } else {
        block.SetMaxLines(0).expect("TextBlock::SetMaxLines");
        block
            .SetTextTrimming(TextTrimming::None)
            .expect("TextBlock::SetTextTrimming");
    }
}

/// Fills `block`'s inline runs from a styled string.
fn apply_styled_content(
    block: &TextBlock,
    content: &StyledStr,
    alignment: HorizontalAlignment,
    env: &Environment,
) {
    let inlines = crate::util::inlines(&block.Inlines().expect("TextBlock::Inlines"));
    inlines.Clear().expect("InlineCollection::Clear");
    for (text, style) in content.chunks() {
        let run = Run::new().expect("Run::new");
        run.SetText(text.as_str()).expect("Run::SetText");
        apply_style(&run, style, env);
        inlines
            .Append(&run.cast::<Inline>().expect("Run is an Inline"))
            .expect("InlineCollection::Append");
    }
    block
        .SetTextAlignment(text_alignment(alignment))
        .expect("TextBlock::SetTextAlignment");
}

/// Projects a `Style` chunk onto a `Run`'s text properties.
fn apply_style(run: &Run, style: &Style, env: &Environment) {
    // Font and foreground setters live on `ITextElement`, not `Run`.
    let text = run.cast::<ITextElement>().expect("Run is a TextElement");
    let resolved: ResolvedFont = style.get_font().resolve(env).snapshot();
    text.SetFontSize(f64::from(resolved.size.max(1.0)))
        .expect("TextElement::SetFontSize");
    text.SetFontWeight(WinUiFontWeight {
        weight: font_weight_value(resolved.weight),
    })
    .expect("TextElement::SetFontWeight");
    if let Some(family) = resolved.family.as_ref() {
        let family = FontFamily::CreateInstanceWithName(family.as_str())
            .expect("FontFamily::CreateInstanceWithName");
        text.SetFontFamily(&family)
            .expect("TextElement::SetFontFamily");
    }
    if style.get_italic() {
        text.SetFontStyle(FontStyle::Italic)
            .expect("TextElement::SetFontStyle");
    }
    let mut decorations = TextDecorations::None;
    if style.get_underline() {
        decorations |= TextDecorations::Underline;
    }
    if style.get_strikethrough() {
        decorations |= TextDecorations::Strikethrough;
    }
    if decorations != TextDecorations::None {
        text.SetTextDecorations(decorations)
            .expect("TextElement::SetTextDecorations");
    }
    if let Some(foreground) = style.get_foreground() {
        let resolved = foreground.resolve(env).snapshot();
        let brush = solid_brush(&resolved).expect("SolidColorBrush");
        text.SetForeground(&brush)
            .expect("TextElement::SetForeground");
    }
}

fn text_alignment(alignment: HorizontalAlignment) -> TextAlignment {
    if alignment == HorizontalAlignment::Leading {
        TextAlignment::Left
    } else if alignment == HorizontalAlignment::Center {
        TextAlignment::Center
    } else if alignment == HorizontalAlignment::Trailing {
        TextAlignment::Right
    } else {
        panic!("unsupported horizontal alignment for WinUI text: {alignment:?}")
    }
}

/// `FontWeight` is a plain `u16` struct; map `WaterUI` weights to OpenType
/// weight values.
const fn font_weight_value(weight: WaterUiFontWeight) -> u16 {
    match weight {
        WaterUiFontWeight::Thin => 100,
        WaterUiFontWeight::UltraLight => 200,
        WaterUiFontWeight::Light => 300,
        WaterUiFontWeight::Normal => 400,
        WaterUiFontWeight::Medium => 500,
        WaterUiFontWeight::SemiBold => 600,
        WaterUiFontWeight::Bold => 700,
        WaterUiFontWeight::UltraBold => 800,
        WaterUiFontWeight::Black => 900,
    }
}
