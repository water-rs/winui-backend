//! Collection views: `List` and `TabsLayout`.
#![allow(clippy::inline_always, clippy::ref_as_ptr)] // generated `implement` macro items

use std::cell::RefCell;
use std::rc::Rc;

use nami::Signal;
use waterui_backend_core::ChildView;
use waterui_controls::badge::BadgeValue;
use waterui_controls::list::{ListConfig, ListRowConfig, RowLayout};
use waterui_controls::slot::IconSlot;
use waterui_core::id::Id;
use waterui_core::{Environment, NativeView as _};
use waterui_navigation::tab::{TabStyle, TabsLayout};
use windows_core::{Interface, Ref, implement};

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::renderer::WinUiRenderer;
use crate::util::{framework, store_event_revoker, store_watcher_guards};

/// `IElementFactory` that realizes list rows on demand.
///
/// The repeater's items source is a plain index vector; `GetElement` is
/// invoked only for rows inside the viewport plus the cache margin, so a
/// 100,000-row list materializes a handful of elements instead of blocking
/// the UI thread on eager realization.
#[implement(IElementFactory)]
struct RowFactory {
    build_row: Box<dyn Fn(usize) -> UIElement>,
}

impl IElementFactory_Impl for RowFactory_Impl {
    fn GetElement(&self, args: Ref<ElementFactoryGetArgs>) -> windows_core::Result<UIElement> {
        let index = usize::try_from(
            args.ok()?
                .Data()?
                .cast::<windows_reference::IReference<i32>>()?
                .Value()?,
        )
        .expect("row indices are non-negative");
        Ok((self.build_row)(index))
    }

    fn RecycleElement(&self, _args: Ref<ElementFactoryRecycleArgs>) -> windows_core::Result<()> {
        // Rows are arbitrary WaterUI view trees, not rebindable containers;
        // recycling is optional, so cleared elements are simply discarded.
        Ok(())
    }
}

/// Builds the repeater's items source: each item is the row index boxed as an
/// `IInspectable` (`ItemsRepeater` only accepts `IVector<IInspectable>`).
fn index_vector(count: usize) -> windows_core::IInspectable {
    let items: Vec<Option<windows_core::IInspectable>> = (0..i32::try_from(count)
        .expect("row count fits i32"))
        .map(|index| Some(PropertyValue::CreateInt32(index).expect("PropertyValue::CreateInt32")))
        .collect();
    windows_collections::IVector::<windows_core::IInspectable>::from(items)
        .cast::<windows_core::IInspectable>()
        .expect("IVector is an IInspectable")
}

/// Renders a key/value [`ListRowConfig`] as a two-column inline or two-row
/// detail `Grid` using the active theme's secondary foreground for default values.
pub(crate) fn render_list_row<C: ChildView<WinUiRenderer>>(
    config: ListRowConfig<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let (label, value, layout, value_color) = config.into_parts();
    let label_element = label.build().realize(renderer, env, ()).into_element();

    let mut value_env = env.clone();
    if let Some(color) = value_color {
        waterui::theme::install_color_signal::<waterui::theme::color::Foreground>(
            &mut value_env,
            color.resolve(env),
        );
    } else if let Some(muted) =
        waterui::theme::installed_color_signal::<waterui::theme::color::MutedForeground>(env)
    {
        waterui::theme::install_color_signal::<waterui::theme::color::Foreground>(
            &mut value_env,
            muted,
        );
    }
    let value_element = renderer.render(value, &value_env);

    let grid = Grid::new().expect("Grid::new");
    if layout == RowLayout::Detail {
        grid.SetRowSpacing(2.0).expect("Grid::SetRowSpacing");
        let rows = crate::util::vector::<_, RowDefinition>(
            &grid.RowDefinitions().expect("Grid::RowDefinitions"),
        );
        for _ in 0..2 {
            let row = RowDefinition::new().expect("RowDefinition::new");
            row.SetHeight(GridLength {
                value: 1.0,
                grid_unit_type: GridUnitType::Auto,
            })
            .expect("RowDefinition::SetHeight");
            rows.Append(&row).expect("RowDefinitions::Append");
        }
        Grid::SetRow(&framework(&label_element), 0).expect("Grid::SetRow");
        Grid::SetRow(&framework(&value_element), 1).expect("Grid::SetRow");
    } else {
        grid.SetColumnSpacing(12.0).expect("Grid::SetColumnSpacing");
        let columns = crate::util::vector::<_, ColumnDefinition>(
            &grid.ColumnDefinitions().expect("Grid::ColumnDefinitions"),
        );
        for unit in [GridUnitType::Star, GridUnitType::Auto] {
            let column = ColumnDefinition::new().expect("ColumnDefinition::new");
            column
                .SetWidth(GridLength {
                    value: 1.0,
                    grid_unit_type: unit,
                })
                .expect("ColumnDefinition::SetWidth");
            columns.Append(&column).expect("ColumnDefinitions::Append");
        }
        let label_fe = framework(&label_element);
        label_fe
            .SetVerticalAlignment(VerticalAlignment::Center)
            .expect("SetVerticalAlignment");
        Grid::SetColumn(&label_fe, 0).expect("Grid::SetColumn");

        let value_fe = framework(&value_element);
        value_fe
            .SetVerticalAlignment(VerticalAlignment::Center)
            .expect("SetVerticalAlignment");
        value_fe
            .SetHorizontalAlignment(HorizontalAlignment::Right)
            .expect("SetHorizontalAlignment");
        Grid::SetColumn(&value_fe, 1).expect("Grid::SetColumn");
    }

    let items = crate::util::children(&grid);
    items
        .Append(&label_element)
        .expect("Grid::Children::Append");
    items
        .Append(&value_element)
        .expect("Grid::Children::Append");

    WinUiNode::new(grid.cast().expect("Grid is a UIElement"), stretch_axis)
}

/// Renders a virtualizing `ItemsRepeater` inside a `ScrollViewer`; rows are
/// realized lazily through `RowFactory`.
#[allow(clippy::too_many_lines)]
pub(crate) fn render_list<C: ChildView<WinUiRenderer>>(
    config: &ListConfig<C>,
    env: &Environment,
    renderer: &WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = config.stretch_axis();
    let contents = config.contents().clone();
    let env = env.clone();

    let repeater = ItemsRepeater::new().expect("ItemsRepeater::new");
    let row_snapshot = Rc::new(RefCell::new(contents.snapshot()));
    let factory: IElementFactory = RowFactory {
        build_row: {
            let snapshot = row_snapshot.clone();
            let env = env.clone();
            let ui = renderer.ui_thread().clone();
            Box::new(move |index| {
                let item = snapshot
                    .borrow()
                    .get_view(index)
                    .expect("ItemsRepeater only requests indices below the items-source count");
                let mut renderer = WinUiRenderer::new(ui.clone());
                item.realize(&mut renderer, &env, ()).into_element()
            })
        },
    }
    .into();
    repeater
        .SetItemTemplate(
            &factory
                .cast::<windows_core::IInspectable>()
                .expect("IElementFactory is an IInspectable"),
        )
        .expect("ItemsRepeater::SetItemTemplate");
    repeater
        .SetItemsSource(&index_vector(row_snapshot.borrow().len()))
        .expect("ItemsRepeater::SetItemsSource");

    // Reactive refresh: a changed collection swaps the items source and
    // the repeater re-virtualizes against the new count.
    let ui = renderer.ui_thread().clone();
    let weak = repeater
        .downgrade()
        .expect("ItemsRepeater supports weak refs");
    let mut guards = vec![contents.watch(.., {
        let row_snapshot = row_snapshot.clone();
        move |ctx, _change| {
            let snapshot = ctx.value().clone();
            let weak = weak.clone();
            let ui = ui.clone();
            let row_snapshot = row_snapshot.clone();
            ui.enqueue(move || {
                // The row snapshot and the item count swap together on the
                // dispatcher: a layout pass between the two would index past
                // the end of one of them.
                *row_snapshot.borrow_mut() = snapshot;
                let count = row_snapshot.borrow().len();
                if let Some(repeater) = weak.upgrade() {
                    repeater
                        .SetItemsSource(&index_vector(count))
                        .expect("ItemsRepeater::SetItemsSource");
                }
            });
        }
    })];

    // Programmatic scroll-to-tag: resolve the target tag to its row index,
    // realize that row, and ask the ancestor ScrollViewer to bring it into
    // view.
    if let Some(controller) = config.scroll_controller() {
        let request = controller.request();
        let row_tags = controller.row_tags().clone();
        let ui = renderer.ui_thread().clone();
        let weak = repeater.downgrade().expect("weak ref");
        let row_snapshot = row_snapshot.clone();
        guards.push(controller.generation().watch(move |_| {
            let request = request.snapshot();
            let weak = weak.clone();
            let row_tags = row_tags.clone();
            let row_snapshot = row_snapshot.clone();
            ui.enqueue(move || {
                let target = *request.target();
                let target_index = {
                    let snapshot = row_snapshot.borrow();
                    snapshot.range().find(|&index| {
                        snapshot
                            .get_id(index)
                            .and_then(|raw_id| row_tags.tag(raw_id))
                            == Some(target)
                    })
                };
                if let Some(index) = target_index
                    && let Some(repeater) = weak.upgrade()
                {
                    let options = BringIntoViewOptions::new().expect("BringIntoViewOptions::new");
                    options
                        .SetAnimationDesired(request.animation().is_some())
                        .expect("BringIntoViewOptions::SetAnimationDesired");
                    repeater
                        .GetOrCreateElement(
                            i32::try_from(index).expect("scroll target index fits i32"),
                        )
                        .expect("ItemsRepeater::GetOrCreateElement")
                        .StartBringIntoViewWithOptions(&options)
                        .expect("UIElement::StartBringIntoViewWithOptions");
                }
            });
        }));
    }

    let viewer = ScrollViewer::new().expect("ScrollViewer::new");
    viewer
        .SetVerticalScrollBarVisibility(ScrollBarVisibility::Auto)
        .expect("ScrollViewer::SetVerticalScrollBarVisibility");
    viewer
        .SetHorizontalScrollBarVisibility(ScrollBarVisibility::Disabled)
        .expect("ScrollViewer::SetHorizontalScrollBarVisibility");
    viewer
        .cast::<ContentControl>()
        .expect("ScrollViewer is a ContentControl")
        .SetContent(&repeater.cast::<UIElement>().expect("UIElement"))
        .expect("ContentControl::SetContent");

    let element = framework(&viewer.cast().expect("UIElement"));
    store_watcher_guards(&element, guards);
    WinUiNode::new(
        element.cast().expect("FrameworkElement is a UIElement"),
        stretch_axis,
    )
}

/// Renders a `TabView` for the tab-bar style and a `NavigationView` in `Left`
/// pane mode for the sidebar style.
pub(crate) fn render_tabs<C: ChildView<WinUiRenderer>>(
    layout: TabsLayout<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> WinUiNode {
    let stretch_axis = layout.stretch_axis();
    let element = match layout.style() {
        TabStyle::Sidebar => render_sidebar_tabs(layout, env, renderer),
        _ => render_tab_view(layout, env, renderer),
    };
    WinUiNode::new(element, stretch_axis)
}

/// Applies a [`BadgeValue`] to an `InfoBadge` / visibility pair.
fn apply_badge_value(host: &Border, value: &BadgeValue, env: &Environment) {
    let host_ui: UIElement = host.cast().expect("Border is a UIElement");
    match value {
        BadgeValue::Hidden | BadgeValue::Count(0) => {
            host_ui
                .SetVisibility(Visibility::Collapsed)
                .expect("UIElement::SetVisibility");
        }
        BadgeValue::Dot => {
            let badge = InfoBadge::new().expect("InfoBadge::new");
            badge.SetValue(-1).expect("InfoBadge::SetValue");
            host.SetChild(&badge.cast::<UIElement>().expect("UIElement"))
                .expect("Border::SetChild");
            host_ui
                .SetVisibility(Visibility::Visible)
                .expect("UIElement::SetVisibility");
        }
        BadgeValue::Count(count) => {
            let badge = InfoBadge::new().expect("InfoBadge::new");
            badge
                .SetValue(i32::try_from(*count).unwrap_or(i32::MAX))
                .expect("InfoBadge::SetValue");
            host.SetChild(&badge.cast::<UIElement>().expect("UIElement"))
                .expect("Border::SetChild");
            host_ui
                .SetVisibility(Visibility::Visible)
                .expect("UIElement::SetVisibility");
        }
        BadgeValue::Text(text) => {
            let block = TextBlock::new().expect("TextBlock::new");
            let plain = text
                .resolve(env)
                .content()
                .snapshot()
                .to_plain()
                .to_string();
            block.SetText(plain.as_str()).expect("TextBlock::SetText");
            host.SetChild(&block.cast::<UIElement>().expect("UIElement"))
                .expect("Border::SetChild");
            host_ui
                .SetVisibility(Visibility::Visible)
                .expect("UIElement::SetVisibility");
        }
    }
}

/// Builds the tab header: optional icon view, the label view, and an optional
/// badge — combined in a horizontal panel when needed.
fn tab_header<C: ChildView<WinUiRenderer>>(
    label_view: C,
    icon: Option<&IconSlot<C>>,
    badge: Option<&nami::Computed<BadgeValue>>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
    guards: &mut Vec<nami::watcher::BoxWatcherGuard>,
) -> UIElement {
    let label = label_view.realize(renderer, env, ()).into_element();
    let icon_element = icon.map(|icon| icon.build().realize(renderer, env, ()).into_element());

    let badge_element = badge.map(|badge| {
        let host = Border::new().expect("Border::new");
        apply_badge_value(&host, &badge.snapshot(), env);
        let weak = host.downgrade().expect("weak ref");
        let ui = renderer.ui_thread().clone();
        let env_for_watch = env.clone();
        guards.push(badge.watch(move |ctx| {
            let value = ctx.into_value();
            let weak = weak.clone();
            let env = env_for_watch.clone();
            ui.enqueue(move || {
                if let Some(host) = weak.upgrade() {
                    apply_badge_value(&host, &value, &env);
                }
            });
        }));
        host.cast::<UIElement>().expect("UIElement")
    });

    if icon_element.is_none() && badge_element.is_none() {
        return label;
    }

    let panel = StackPanel::new().expect("StackPanel::new");
    panel
        .SetOrientation(Orientation::Horizontal)
        .expect("StackPanel::SetOrientation");
    panel.SetSpacing(6.0).expect("StackPanel::SetSpacing");
    let children = crate::util::children(&panel);
    if let Some(icon) = icon_element {
        children.Append(&icon).expect("Append icon");
    }
    children.Append(&label).expect("Append label");
    if let Some(badge) = badge_element {
        children.Append(&badge).expect("Append badge");
    }
    panel.cast().expect("StackPanel is a UIElement")
}

#[allow(clippy::too_many_lines)]
fn render_tab_view<C: ChildView<WinUiRenderer>>(
    layout: TabsLayout<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> UIElement {
    let (selection, tabs, _style, _minimize, _accessory) = layout.into_parts();
    let tab_view = TabView::new().expect("TabView::new");
    tab_view
        .SetIsAddTabButtonVisible(false)
        .expect("TabView::SetIsAddTabButtonVisible");

    let snapshot = tabs.snapshot();
    let mut ids: Vec<Id> = Vec::with_capacity(snapshot.len());
    let mut guards = Vec::new();
    let mut items: Vec<windows_core::IInspectable> = Vec::with_capacity(snapshot.len());

    for index in snapshot.range() {
        let id = snapshot
            .get_id(index)
            .expect("TabsLayout snapshot yields valid id");
        let tab = snapshot
            .get_view(index)
            .expect("TabsLayout snapshot yields valid tab");
        ids.push(id);

        let item = TabViewItem::new().expect("TabViewItem::new");
        let header = tab_header(
            tab.label().build(),
            tab.icon(),
            tab.badge(),
            env,
            renderer,
            &mut guards,
        );
        item.SetHeader(&header).expect("TabViewItem::SetHeader");
        item.SetIsClosable(false)
            .expect("TabViewItem::SetIsClosable");

        let content = tab
            .content()
            .build()
            .realize(renderer, env, ())
            .into_element();
        item.cast::<ContentControl>()
            .expect("TabViewItem is a ContentControl")
            .SetContent(&content)
            .expect("ContentControl::SetContent");
        item.cast::<Control>()
            .expect("TabViewItem is a Control")
            .SetIsEnabled(tab.enabled().snapshot())
            .expect("Control::SetIsEnabled");
        items.push(
            item.cast::<windows_core::IInspectable>()
                .expect("IInspectable"),
        );
    }

    // Feed the strip through `TabItemsSource`, which binds the inner
    // `ListView`'s `ItemsSource` directly. Items appended to `TabItems` are
    // copied into the `ListView` on load and never materialize in practice.
    let source_vec: Vec<Option<windows_core::IInspectable>> =
        items.iter().cloned().map(Some).collect();
    let source = windows_collections::IVector::<windows_core::IInspectable>::from(source_vec)
        .cast::<windows_core::IInspectable>()
        .expect("IVector is an IInspectable");
    tab_view
        .SetTabItemsSource(&source)
        .expect("TabView::SetTabItemsSource");

    // The default style aligns the `TabView` to the top with only its
    // desired height, which collapses the `*` content row; stretch it to
    // fill the slot its parent arranges.
    tab_view
        .cast::<FrameworkElement>()
        .expect("FrameworkElement")
        .SetVerticalAlignment(VerticalAlignment::Stretch)
        .expect("SetVerticalAlignment");

    if let Some(index) = ids.iter().position(|id| *id == selection.snapshot()) {
        // Selection must go through `SelectedItem`: on an `ItemsSource`-bound
        // list `SelectedIndex` cannot push into the `ListView` before its
        // containers exist, so the item stays unselected and content blank.
        tab_view
            .SetSelectedItem(&items[index])
            .expect("TabView::SetSelectedItem");
    }

    let selection_for_event = selection.clone();
    let ids_for_event = ids.clone();
    let revoker = tab_view
        .SelectionChanged(move |sender, _args| {
            let Ok(sender) = sender.ok() else {
                return;
            };
            let tab_view = sender.cast::<TabView>().expect("sender is the TabView");
            let index = tab_view.SelectedIndex().expect("TabView::SelectedIndex");
            if index >= 0
                && let Some(id) = ids_for_event
                    .as_slice()
                    .get(usize::try_from(index).expect("index non-negative"))
                    .copied()
                && selection_for_event.snapshot() != id
            {
                selection_for_event.set(id);
            }
        })
        .expect("TabView::SelectionChanged");
    let element = framework(&tab_view.cast().expect("UIElement"));
    store_event_revoker(&element, revoker);

    let ui = renderer.ui_thread().clone();
    let weak = tab_view.downgrade().expect("weak ref");
    guards.push(selection.watch(move |ctx| {
        let value = ctx.into_value();
        let weak = weak.clone();
        let ui = ui.clone();
        let ids = ids.clone();
        let items = items.clone();
        ui.enqueue(move || {
            if let Some(tab_view) = weak.upgrade()
                && let Some(index) = ids.iter().position(|id| *id == value)
            {
                // `SelectedItem` is a no-op when already selected, so this
                // cannot feed back into the `SelectionChanged` handler.
                tab_view
                    .SetSelectedItem(&items[index])
                    .expect("SetSelectedItem");
            }
        });
    }));

    store_watcher_guards(&element, guards);
    element.cast().expect("FrameworkElement is a UIElement")
}

#[allow(clippy::too_many_lines)] // flat registration/wiring code
fn render_sidebar_tabs<C: ChildView<WinUiRenderer>>(
    layout: TabsLayout<C>,
    env: &Environment,
    renderer: &mut WinUiRenderer,
) -> UIElement {
    let (selection, tabs, _style, _minimize, _accessory) = layout.into_parts();
    let nav = NavigationView::new().expect("NavigationView::new");
    nav.cast::<INavigationView2>()
        .expect("NavigationView supports INavigationView2")
        .SetPaneDisplayMode(NavigationViewPaneDisplayMode::Left)
        .expect("NavigationView::SetPaneDisplayMode");
    nav.SetIsSettingsVisible(false)
        .expect("NavigationView::SetIsSettingsVisible");

    let menu_items = crate::util::vector::<_, windows_core::IInspectable>(
        &nav.MenuItems().expect("NavigationView::MenuItems"),
    );

    let snapshot = tabs.snapshot();
    let mut ids: Vec<Id> = Vec::with_capacity(snapshot.len());
    let mut guards = Vec::new();
    let mut contents: Vec<UIElement> = Vec::with_capacity(snapshot.len());

    for index in snapshot.range() {
        let id = snapshot
            .get_id(index)
            .expect("TabsLayout snapshot yields valid id");
        let tab = snapshot
            .get_view(index)
            .expect("TabsLayout snapshot yields valid tab");
        ids.push(id);
        contents.push(
            tab.content()
                .build()
                .realize(renderer, env, ())
                .into_element(),
        );

        let item = NavigationViewItem::new().expect("NavigationViewItem::new");
        let header = tab_header(
            tab.label().build(),
            tab.icon(),
            tab.badge(),
            env,
            renderer,
            &mut guards,
        );
        item.cast::<ContentControl>()
            .expect("NavigationViewItem is a ContentControl")
            .SetContent(&header)
            .expect("ContentControl::SetContent");
        item.cast::<Control>()
            .expect("NavigationViewItem is a Control")
            .SetIsEnabled(tab.enabled().snapshot())
            .expect("Control::SetIsEnabled");
        menu_items
            .Append(
                &item
                    .cast::<windows_core::IInspectable>()
                    .expect("IInspectable"),
            )
            .expect("IVector::Append");
    }

    let contents = Rc::new(contents);
    let content_host = nav
        .cast::<ContentControl>()
        .expect("NavigationView is a ContentControl");
    let show = {
        let content_host = content_host;
        let contents = contents.clone();
        Rc::new(move |index: usize| {
            content_host
                .SetContent(&contents[index])
                .expect("NavigationView::SetContent");
        })
    };

    if let Some(index) = ids.iter().position(|id| *id == selection.snapshot()) {
        let selected = menu_items
            .GetAt(u32::try_from(index).expect("tab index fits u32"))
            .expect("IVector::GetAt");
        nav.SetSelectedItem(&selected).expect("SetSelectedItem");
        show(index);
    }

    let selection_for_event = selection.clone();
    let ids_for_event = ids.clone();
    let show_for_event = show.clone();
    let revoker = nav
        .SelectionChanged(move |sender, _args| {
            let Ok(sender) = sender.ok() else {
                return;
            };
            let nav = sender
                .cast::<NavigationView>()
                .expect("sender is the NavigationView");
            let selected = nav.SelectedItem().expect("SelectedItem");
            let menu_items = crate::util::vector::<_, windows_core::IInspectable>(
                &nav.MenuItems().expect("MenuItems"),
            );
            let mut index = 0u32;
            if menu_items
                .IndexOf(&selected, &mut index)
                .expect("IVector::IndexOf")
            {
                let index = index as usize;
                show_for_event(index);
                if let Some(id) = ids_for_event.as_slice().get(index).copied()
                    && selection_for_event.snapshot() != id
                {
                    selection_for_event.set(id);
                }
            }
        })
        .expect("NavigationView::SelectionChanged");
    let element = framework(&nav.cast().expect("UIElement"));
    store_event_revoker(&element, revoker);

    let ui = renderer.ui_thread().clone();
    let weak = nav.downgrade().expect("weak ref");
    guards.push(selection.watch(move |ctx| {
        let value = ctx.into_value();
        let weak = weak.clone();
        let ui = ui.clone();
        let ids = ids.clone();
        let show = show.clone();
        ui.enqueue(move || {
            if let Some(nav) = weak.upgrade()
                && let Some(index) = ids.iter().position(|id| *id == value)
            {
                let item = crate::util::vector::<_, windows_core::IInspectable>(
                    &nav.MenuItems().expect("MenuItems"),
                )
                .GetAt(u32::try_from(index).expect("tab index fits u32"))
                .expect("GetAt");
                nav.SetSelectedItem(&item).expect("SetSelectedItem");
                show(index);
            }
        });
    }));

    store_watcher_guards(&element, guards);
    element.cast().expect("FrameworkElement is a UIElement")
}
