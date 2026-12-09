//! Basic `WinUI` controls: button, toggle, slider, text entry, stepper,
//! progress.

use std::cell::RefCell;

use nami::Signal;
use waterui_backend_core::ChildView;
use waterui_controls::button::{ButtonConfig, ButtonStyle};
use waterui_controls::progress::{ProgressConfig, ProgressStyle};
use waterui_controls::slider::SliderConfig;
use waterui_controls::stepper::StepperConfig;
use waterui_controls::text_field::TextFieldConfig;
use waterui_controls::toggle::{ToggleConfig, ToggleStyle};
use waterui_core::handler::ReportExtraction as _;
use waterui_core::{Environment, NativeView as _};
use waterui_form::secure::SecureFieldConfig;
use waterui_text::styled::StyledStr;
use windows_core::Interface;

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::executor::enqueue_on_ui_thread;
use crate::renderer::WinUiRenderer;
use crate::util::{store_event_revoker, store_watcher_guard, store_watcher_guards};

/// Renders `Button` — or `HyperlinkButton` for frameless styles.
pub(crate) fn render_button<C: ChildView<WinUiRenderer>>(
    config: ButtonConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, action, style, _size) = config.into_parts();
    let label = label.build().realize(renderer, env, ()).into_element();

    // `BoxedAction` is `FnMut`; the Click delegate is `Fn`, so it goes
    // behind a `RefCell` on the UI thread.
    let action = RefCell::new(action);
    let env_for_click = env.clone();
    let wire_click = move |element: &UIElement| {
        element
            .cast::<ButtonBase>()
            .expect("button is a ButtonBase")
            .Click(move |_, _| {
                (action.borrow_mut())(&env_for_click).report_extraction();
            })
            .expect("ButtonBase::Click")
    };

    let element: FrameworkElement = match style {
        ButtonStyle::Plain | ButtonStyle::Borderless | ButtonStyle::Link => {
            let button = HyperlinkButton::new().expect("HyperlinkButton::new");
            button
                .cast::<ContentControl>()
                .expect("ContentControl")
                .SetContent(&label)
                .expect("HyperlinkButton::SetContent");
            let revoker = wire_click(&button.cast::<UIElement>().expect("UIElement"));
            let element: FrameworkElement = button
                .cast()
                .expect("HyperlinkButton is a FrameworkElement");
            store_event_revoker(&element, revoker);
            element
        }
        ButtonStyle::Automatic | ButtonStyle::Bordered | ButtonStyle::BorderedProminent => {
            let button = Button::new().expect("Button::new");
            button
                .cast::<ContentControl>()
                .expect("ContentControl")
                .SetContent(&label)
                .expect("Button::SetContent");
            let revoker = wire_click(&button.cast::<UIElement>().expect("UIElement"));
            let element: FrameworkElement = button.cast().expect("Button is a FrameworkElement");
            store_event_revoker(&element, revoker);
            element
        }
        _ => panic!("unsupported ButtonStyle on the WinUI backend: {style:?}"),
    };
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Renders `Link` as a native `HyperlinkButton` bound to its reactive destination URI.
#[cfg(waterui_feature = "link")]
pub(crate) fn render_link<C: ChildView<WinUiRenderer>>(
    config: waterui_controls::link::LinkConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, url) = config.into_parts();
    let label_element = label.build().realize(renderer, env, ()).into_element();

    let button = HyperlinkButton::new().expect("HyperlinkButton::new");
    button
        .cast::<ContentControl>()
        .expect("HyperlinkButton is a ContentControl")
        .SetContent(&label_element)
        .expect("HyperlinkButton::SetContent");

    let queue = renderer.executor().queue().clone();
    let weak = button.downgrade().expect("HyperlinkButton::downgrade");
    let (initial_url, guard) = crate::util::subscribe_then_get(&url, move |ctx| {
        let next_url = ctx.into_value().as_str().to_owned();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(button) = weak.upgrade() {
                apply_hyperlink_uri(&button, &next_url);
            }
        });
    });
    apply_hyperlink_uri(&button, initial_url.as_str());

    let element: FrameworkElement = button
        .cast()
        .expect("HyperlinkButton is a FrameworkElement");
    store_watcher_guard(&element, guard);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

#[cfg(waterui_feature = "link")]
fn apply_hyperlink_uri(button: &HyperlinkButton, url: &str) {
    if let Ok(uri) = Uri::CreateUri(url) {
        let _ = button.SetNavigateUri(&uri);
    }
}

/// Renders a `ToggleSwitch` (switch style) or `CheckBox`, two-way bound.
pub(crate) fn render_toggle<C: ChildView<WinUiRenderer>>(
    config: ToggleConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, toggle, style, _size, _mixed) = config.into_parts();
    let label = label.build().realize(renderer, env, ()).into_element();
    let element = match style {
        ToggleStyle::Switch | ToggleStyle::Automatic => {
            render_toggle_switch(&label, toggle, renderer)
        }
        ToggleStyle::Checkbox => render_checkbox(&label, toggle, renderer),
        _ => panic!("unsupported ToggleStyle on the WinUI backend"),
    };
    WinUiNode::new(element, stretch_axis)
}

fn render_toggle_switch(
    label: &UIElement,
    binding: nami::Binding<bool>,
    renderer: &WinUiRenderer,
) -> UIElement {
    let switch = ToggleSwitch::new().expect("ToggleSwitch::new");
    switch.SetHeader(label).expect("ToggleSwitch::SetHeader");

    switch
        .SetIsOn(binding.snapshot())
        .expect("ToggleSwitch::SetIsOn");

    let queue = renderer.executor().queue().clone();
    let weak = switch.downgrade().expect("ToggleSwitch supports weak refs");
    let guard = binding.watch(move |ctx| {
        let value = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(switch) = weak.upgrade()
                && switch.IsOn().is_ok_and(|on| on != value)
            {
                switch.SetIsOn(value).expect("ToggleSwitch::SetIsOn");
            }
        });
    });

    let revoker = switch
        .Toggled(move |sender, _| {
            if let Ok(sender) = sender.ok() {
                let switch: ToggleSwitch = sender.cast().expect("ToggleSwitch");
                binding.set(switch.IsOn().unwrap_or(false));
            }
        })
        .expect("ToggleSwitch::Toggled");

    let element: FrameworkElement = switch.cast().expect("ToggleSwitch is a FrameworkElement");
    store_watcher_guard(&element, guard);
    store_event_revoker(&element, revoker);
    element.cast().expect("FrameworkElement is a UIElement")
}

fn render_checkbox(
    label: &UIElement,
    binding: nami::Binding<bool>,
    renderer: &WinUiRenderer,
) -> UIElement {
    let checkbox = CheckBox::new().expect("CheckBox::new");
    checkbox
        .cast::<ContentControl>()
        .expect("ContentControl")
        .SetContent(label)
        .expect("CheckBox::SetContent");

    let toggle: ToggleButton = checkbox.cast().expect("CheckBox is a ToggleButton");
    toggle
        .SetIsChecked(Some(binding.snapshot()))
        .expect("ToggleButton::SetIsChecked");

    let queue = renderer.executor().queue().clone();
    let weak = toggle.downgrade().expect("ToggleButton supports weak refs");
    let guard = binding.watch(move |ctx| {
        let value = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(toggle) = weak.upgrade()
                && toggle.IsChecked().is_ok_and(|on| on != value)
            {
                toggle
                    .SetIsChecked(Some(value))
                    .expect("ToggleButton::SetIsChecked");
            }
        });
    });

    let binding_checked = binding.clone();
    let checked = toggle
        .Checked(move |_, _| {
            binding_checked.set(true);
        })
        .expect("ToggleButton::Checked");
    let unchecked = toggle
        .Unchecked(move |_, _| {
            binding.set(false);
        })
        .expect("ToggleButton::Unchecked");

    let element: FrameworkElement = checkbox.cast().expect("CheckBox is a FrameworkElement");
    store_watcher_guard(&element, guard);
    store_event_revoker(&element, checked);
    store_event_revoker(&element, unchecked);
    element.cast().expect("FrameworkElement is a UIElement")
}

/// Renders a `Slider` with optional min/max labels, two-way bound.
#[allow(clippy::too_many_lines)] // flat registration/wiring code
pub(crate) fn render_slider<C: ChildView<WinUiRenderer>>(
    config: SliderConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, min_value_label, max_value_label, range_signal, binding, _size, _formatter, _step) =
        config.into_parts();

    let slider = Slider::new().expect("Slider::new");
    let range_base: RangeBase = slider.cast().expect("Slider is a RangeBase");
    let initial_range = range_signal.snapshot();
    range_base
        .SetMinimum(*initial_range.start())
        .expect("RangeBase::SetMinimum");
    range_base
        .SetMaximum(*initial_range.end())
        .expect("RangeBase::SetMaximum");

    range_base
        .SetValue(binding.snapshot())
        .expect("RangeBase::SetValue");

    let queue = renderer.executor().queue().clone();
    let weak = range_base
        .downgrade()
        .expect("RangeBase supports weak refs");
    let range_guard = range_signal.watch(move |ctx| {
        let next = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(range_base) = weak.upgrade() {
                range_base
                    .SetMinimum(*next.start())
                    .expect("RangeBase::SetMinimum");
                range_base
                    .SetMaximum(*next.end())
                    .expect("RangeBase::SetMaximum");
            }
        });
    });

    let queue = renderer.executor().queue().clone();
    let weak = range_base
        .downgrade()
        .expect("RangeBase supports weak refs");
    let guard = binding.watch(move |ctx| {
        let value = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(range) = weak.upgrade()
                && range
                    .Value()
                    .is_ok_and(|current| (current - value).abs() > f64::EPSILON)
            {
                range.SetValue(value).expect("RangeBase::SetValue");
            }
        });
    });

    let binding_for_event = binding.clone();
    let revoker = range_base
        .ValueChanged(move |_, args| {
            if let Ok(args) = args.ok() {
                let value = args
                    .NewValue()
                    .unwrap_or_else(|_| binding_for_event.snapshot());
                if (binding_for_event.snapshot() - value).abs() > f64::EPSILON {
                    binding_for_event.set(value);
                }
            }
        })
        .expect("RangeBase::ValueChanged");

    // Layout: label on top, then [min-label | slider | max-label].
    let root = StackPanel::new().expect("StackPanel::new");
    root.SetOrientation(Orientation::Vertical)
        .expect("StackPanel::SetOrientation");
    root.SetSpacing(4.0).expect("StackPanel::SetSpacing");
    let children = crate::util::children(&root);
    children
        .Append(&label.build().realize(renderer, env, ()).into_element())
        .expect("Children::Append");

    let row = StackPanel::new().expect("StackPanel::new");
    row.SetOrientation(Orientation::Horizontal)
        .expect("StackPanel::SetOrientation");
    row.SetSpacing(8.0).expect("StackPanel::SetSpacing");
    let row_children = crate::util::children(&row);
    row_children
        .Append(&min_value_label.realize(renderer, env, ()).into_element())
        .expect("Children::Append");
    row_children
        .Append(&slider.cast::<UIElement>().expect("Slider is a UIElement"))
        .expect("Children::Append");
    row_children
        .Append(&max_value_label.realize(renderer, env, ()).into_element())
        .expect("Children::Append");
    children
        .Append(&row.cast::<UIElement>().expect("StackPanel is a UIElement"))
        .expect("Children::Append");

    let element: FrameworkElement = root.cast().expect("StackPanel is a FrameworkElement");
    store_watcher_guards(&element, [guard, range_guard]);
    store_event_revoker(&element, revoker);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Renders a `TextBox` two-way bound to the `StyledStr` binding as plain text.
#[allow(clippy::too_many_lines)] // flat registration/wiring code
pub(crate) fn render_text_field<C: ChildView<WinUiRenderer>>(
    config: TextFieldConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (
        label,
        binding,
        prompt,
        _keyboard,
        _content_type,
        _autocapitalization,
        _autocorrect,
        _submit_label,
        _selection_menu,
        line_limit,
        on_submit,
    ) = config.into_parts();

    let textbox = TextBox::new().expect("TextBox::new");
    let prompt_content = prompt.content().clone();
    textbox
        .SetPlaceholderText(prompt_content.snapshot().to_plain().as_str())
        .expect("TextBox::SetPlaceholderText");
    let is_line_limited = line_limit.snapshot().is_some();
    if !is_line_limited {
        textbox
            .SetAcceptsReturn(true)
            .expect("TextBox::SetAcceptsReturn");
    }

    textbox
        .SetText(binding.snapshot().to_plain().as_str())
        .expect("TextBox::SetText");

    let queue = renderer.executor().queue().clone();
    let weak = textbox.downgrade().expect("TextBox supports weak refs");
    let value_guard = binding.watch(move |ctx| {
        let value = ctx.into_value().to_plain().to_string();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(textbox) = weak.upgrade()
                && textbox.Text().is_ok_and(|t| t != value)
            {
                textbox.SetText(&value).expect("TextBox::SetText");
            }
        });
    });

    let queue = renderer.executor().queue().clone();
    let weak = textbox.downgrade().expect("TextBox supports weak refs");
    let prompt_guard = prompt_content.watch(move |ctx| {
        let prompt_text = ctx.into_value().to_plain().to_string();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(textbox) = weak.upgrade() {
                textbox
                    .SetPlaceholderText(&prompt_text)
                    .expect("TextBox::SetPlaceholderText");
            }
        });
    });

    let queue = renderer.executor().queue().clone();
    let weak = textbox.downgrade().expect("TextBox supports weak refs");
    let line_limit_guard = line_limit.watch(move |ctx| {
        let accepts_return = ctx.into_value().is_none();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(textbox) = weak.upgrade() {
                textbox
                    .SetAcceptsReturn(accepts_return)
                    .expect("TextBox::SetAcceptsReturn");
            }
        });
    });

    let binding_for_event = binding.clone();
    let revoker = textbox
        .TextChanged(move |sender, _| {
            if let Ok(sender) = sender.ok()
                && let Ok(textbox) = sender.cast::<TextBox>()
                && let Ok(text) = textbox.Text()
                && text != binding_for_event.snapshot().to_plain()
            {
                binding_for_event.set(StyledStr::plain(text));
            }
        })
        .expect("TextBox::TextChanged");

    // A line-limited field submits on Enter: the control does not accept
    // returns, so preview the key, run `on_submit`, and mark it handled.
    // An unlimited field has `AcceptsReturn` and keeps Enter as a newline,
    // so it never submits.
    let submit_revoker = on_submit.map(|on_submit| {
        let env = env.clone();
        let line_limit = line_limit.clone();
        let element: UIElement = textbox.cast().expect("TextBox is a UIElement");
        element
            .PreviewKeyDown(move |_, args| {
                if line_limit.snapshot().is_some()
                    && let Ok(args) = args.ok()
                    && args.Key().is_ok_and(|key| key == VirtualKey::Enter)
                {
                    on_submit.run(&env);
                    args.SetHandled(true)
                        .expect("KeyRoutedEventArgs::SetHandled");
                }
            })
            .expect("UIElement::PreviewKeyDown")
    });

    // Label above the entry, matching the GTK layout.
    let root = StackPanel::new().expect("StackPanel::new");
    root.SetOrientation(Orientation::Vertical)
        .expect("StackPanel::SetOrientation");
    root.SetSpacing(4.0).expect("StackPanel::SetSpacing");
    let children = crate::util::children(&root);
    children
        .Append(&label.build().realize(renderer, env, ()).into_element())
        .expect("Children::Append");
    children
        .Append(&textbox.cast::<UIElement>().expect("TextBox is a UIElement"))
        .expect("Children::Append");

    let element: FrameworkElement = root.cast().expect("StackPanel is a FrameworkElement");
    store_watcher_guards(&element, [value_guard, prompt_guard, line_limit_guard]);
    store_event_revoker(&element, revoker);
    if let Some(submit_revoker) = submit_revoker {
        store_event_revoker(&element, submit_revoker);
    }
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Renders a `PasswordBox` two-way bound to the secure string.
pub(crate) fn render_secure_field<C: ChildView<WinUiRenderer>>(
    config: SecureFieldConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, binding, _prompt, _content_type, _submit_label, _on_submit) = config.into_parts();

    let password = PasswordBox::new().expect("PasswordBox::new");
    password
        .SetPassword(binding.snapshot().expose())
        .expect("PasswordBox::SetPassword");
    password
        .SetPasswordRevealMode(PasswordRevealMode::Peek)
        .expect("PasswordBox::SetPasswordRevealMode");

    let queue = renderer.executor().queue().clone();
    let weak = password
        .downgrade()
        .expect("PasswordBox supports weak refs");
    let guard = binding.watch(move |ctx| {
        let value = ctx.into_value().expose().to_string();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(password) = weak.upgrade()
                && password.Password().is_ok_and(|p| p != value)
            {
                password
                    .SetPassword(&value)
                    .expect("PasswordBox::SetPassword");
            }
        });
    });

    let binding_for_event = binding.clone();
    let revoker = password
        .PasswordChanged(move |sender, _| {
            if let Ok(sender) = sender.ok()
                && let Ok(password) = sender.cast::<PasswordBox>()
                && let Ok(text) = password.Password()
            {
                binding_for_event.set(text.parse().expect("Secure FromStr is infallible"));
            }
        })
        .expect("PasswordBox::PasswordChanged");

    let root = StackPanel::new().expect("StackPanel::new");
    root.SetOrientation(Orientation::Vertical)
        .expect("StackPanel::SetOrientation");
    root.SetSpacing(4.0).expect("StackPanel::SetSpacing");
    let children = crate::util::children(&root);
    children
        .Append(&label.build().realize(renderer, env, ()).into_element())
        .expect("Children::Append");
    children
        .Append(
            &password
                .cast::<UIElement>()
                .expect("PasswordBox is a UIElement"),
        )
        .expect("Children::Append");

    let element: FrameworkElement = root.cast().expect("StackPanel is a FrameworkElement");
    store_watcher_guard(&element, guard);
    store_event_revoker(&element, revoker);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Renders a `NumberBox` with inline spin buttons.
#[allow(
    clippy::cast_precision_loss,
    reason = "WinUI NumberBox represents stepper values as f64"
)]
#[allow(clippy::too_many_lines)]
pub(crate) fn render_stepper<C: ChildView<WinUiRenderer>>(
    config: StepperConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (binding, step_signal, label, _formatted_value, range_signal, _size) = config.into_parts();

    let number = NumberBox::new().expect("NumberBox::new");
    number
        .SetSpinButtonPlacementMode(NumberBoxSpinButtonPlacementMode::Inline)
        .expect("NumberBox::SetSpinButtonPlacementMode");
    let initial_range = range_signal.snapshot();
    number
        .SetMinimum(*initial_range.start() as f64)
        .expect("NumberBox::SetMinimum");
    number
        .SetMaximum(*initial_range.end() as f64)
        .expect("NumberBox::SetMaximum");
    number
        .SetSmallChange(step_signal.snapshot() as f64)
        .expect("NumberBox::SetSmallChange");

    number
        .SetValue(binding.snapshot() as f64)
        .expect("NumberBox::SetValue");

    let queue = renderer.executor().queue().clone();
    let weak = number.downgrade().expect("NumberBox supports weak refs");
    let guard = binding.watch(move |ctx| {
        let value = ctx.into_value() as f64;
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(number) = weak.upgrade()
                && number
                    .Value()
                    .is_ok_and(|v| (v - value).abs() > f64::EPSILON)
            {
                number.SetValue(value).expect("NumberBox::SetValue");
            }
        });
    });

    let queue = renderer.executor().queue().clone();
    let weak = number.downgrade().expect("NumberBox supports weak refs");
    let step_guard = step_signal.watch(move |ctx| {
        let step = ctx.into_value() as f64;
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(number) = weak.upgrade() {
                number
                    .SetSmallChange(step)
                    .expect("NumberBox::SetSmallChange");
            }
        });
    });

    let queue = renderer.executor().queue().clone();
    let weak = number.downgrade().expect("NumberBox supports weak refs");
    let range_guard = range_signal.watch(move |ctx| {
        let next = ctx.into_value();
        let weak = weak.clone();
        let queue = queue.clone();
        enqueue_on_ui_thread(&queue, move || {
            if let Some(number) = weak.upgrade() {
                number
                    .SetMinimum(*next.start() as f64)
                    .expect("NumberBox::SetMinimum");
                number
                    .SetMaximum(*next.end() as f64)
                    .expect("NumberBox::SetMaximum");
            }
        });
    });

    let binding_for_event = binding.clone();
    let revoker = number
        .ValueChanged(move |_, args| {
            if let Ok(args) = args.ok()
                && let Ok(value) = args.NewValue()
                && value.is_finite()
            {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "stepper values are bounded by the configured i64 range"
                )]
                binding_for_event.set(value.round() as i64);
            }
        })
        .expect("NumberBox::ValueChanged");

    let root = StackPanel::new().expect("StackPanel::new");
    root.SetOrientation(Orientation::Vertical)
        .expect("StackPanel::SetOrientation");
    root.SetSpacing(4.0).expect("StackPanel::SetSpacing");
    let children = crate::util::children(&root);
    children
        .Append(&label.build().realize(renderer, env, ()).into_element())
        .expect("Children::Append");
    children
        .Append(
            &number
                .cast::<UIElement>()
                .expect("NumberBox is a UIElement"),
        )
        .expect("Children::Append");

    let element: FrameworkElement = root.cast().expect("StackPanel is a FrameworkElement");
    store_watcher_guards(&element, [guard, step_guard, range_guard]);
    store_event_revoker(&element, revoker);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Renders `ProgressBar` (linear) or `ProgressRing` (circular/loading).
pub(crate) fn render_progress<C: ChildView<WinUiRenderer>>(
    config: ProgressConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, value_label, value, style, _four_color) = config.into_parts();

    let root = StackPanel::new().expect("StackPanel::new");
    root.SetOrientation(Orientation::Vertical)
        .expect("StackPanel::SetOrientation");
    root.SetSpacing(4.0).expect("StackPanel::SetSpacing");
    let children = crate::util::children(&root);
    children
        .Append(&label.realize(renderer, env, ()).into_element())
        .expect("Children::Append");

    let queue = renderer.executor().queue().clone();
    let guard = match style {
        ProgressStyle::Linear => {
            let bar = ProgressBar::new().expect("ProgressBar::new");
            let bar_range: RangeBase = bar.cast().expect("ProgressBar is a RangeBase");
            bar_range.SetMinimum(0.0).expect("RangeBase::SetMinimum");
            bar_range.SetMaximum(1.0).expect("RangeBase::SetMaximum");
            let initial = value.snapshot();
            bar.SetIsIndeterminate(initial.is_nan())
                .expect("ProgressBar::SetIsIndeterminate");
            if initial.is_finite() {
                bar_range
                    .SetValue(initial.clamp(0.0, 1.0))
                    .expect("RangeBase::SetValue");
            }
            children
                .Append(&bar.cast::<UIElement>().expect("ProgressBar is a UIElement"))
                .expect("Children::Append");
            let weak = bar.downgrade().expect("ProgressBar supports weak refs");
            value.watch(move |ctx| {
                let value = ctx.into_value();
                let weak = weak.clone();
                let queue = queue.clone();
                enqueue_on_ui_thread(&queue, move || {
                    if let Some(bar) = weak.upgrade() {
                        bar.SetIsIndeterminate(value.is_nan())
                            .expect("ProgressBar::SetIsIndeterminate");
                        if value.is_finite() {
                            bar.cast::<RangeBase>()
                                .expect("RangeBase")
                                .SetValue(value.clamp(0.0, 1.0))
                                .expect("RangeBase::SetValue");
                        }
                    }
                });
            })
        }
        ProgressStyle::Circular | ProgressStyle::Loading => {
            let ring = ProgressRing::new().expect("ProgressRing::new");
            ring.SetIsActive(true).expect("ProgressRing::SetIsActive");
            ring.SetMinimum(0.0).expect("ProgressRing::SetMinimum");
            ring.SetMaximum(1.0).expect("ProgressRing::SetMaximum");
            let initial = value.snapshot();
            ring.SetIsIndeterminate(initial.is_nan())
                .expect("ProgressRing::SetIsIndeterminate");
            if initial.is_finite() {
                ring.SetValue(initial.clamp(0.0, 1.0))
                    .expect("ProgressRing::SetValue");
            }
            children
                .Append(
                    &ring
                        .cast::<UIElement>()
                        .expect("ProgressRing is a UIElement"),
                )
                .expect("Children::Append");
            let weak = ring.downgrade().expect("ProgressRing supports weak refs");
            value.watch(move |ctx| {
                let value = ctx.into_value();
                let weak = weak.clone();
                let queue = queue.clone();
                enqueue_on_ui_thread(&queue, move || {
                    if let Some(ring) = weak.upgrade() {
                        ring.SetIsIndeterminate(value.is_nan())
                            .expect("ProgressRing::SetIsIndeterminate");
                        if value.is_finite() {
                            ring.SetValue(value.clamp(0.0, 1.0))
                                .expect("ProgressRing::SetValue");
                        }
                    }
                });
            })
        }
        _ => panic!("unsupported ProgressStyle on the WinUI backend"),
    };
    children
        .Append(&value_label.realize(renderer, env, ()).into_element())
        .expect("Children::Append");

    let element: FrameworkElement = root.cast().expect("StackPanel is a FrameworkElement");
    store_watcher_guard(&element, guard);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}
