//! `Dynamic` — a host that swaps its content when the watched view changes.

use std::cell::Cell;
use std::rc::Rc;

use nami::watcher::Context;
use waterui_backend_core::ChildView;
use waterui_backend_core::dynamic::DynamicNode;
use waterui_core::Environment;
use waterui_core::dynamic::Dynamic;
use waterui_core::layout::StretchAxis;
use windows_core::{Interface, Weak};

#[allow(clippy::wildcard_imports)] // the generated namespace
use crate::bindings::*;
use crate::component::WinUiNode;
use crate::executor::UiThread;
use crate::renderer::WinUiRenderer;

struct WinUiDynamicHost {
    weak: Weak<Border>,
    ui: UiThread,
    env: Environment,
    initial_connect: Rc<Cell<bool>>,
    stretch_axis: Rc<Cell<StretchAxis>>,
    priority: Rc<Cell<i32>>,
}

impl<C: ChildView<WinUiRenderer>> DynamicNode<C> for WinUiDynamicHost {
    fn update(&self, update: Context<C>) {
        let view = update.into_value();
        if self.initial_connect.get() {
            if let Some(host) = self.weak.upgrade() {
                let mut renderer = WinUiRenderer::new(self.ui.clone());
                let node = view.realize(&mut renderer, &self.env, ());
                self.stretch_axis.set(node.stretch_axis());
                self.priority.set(node.priority());
                host.SetChild(node.element()).expect("Border::SetChild");
            }
            return;
        }
        let env = self.env.clone();
        let weak = self.weak.clone();
        let render_ui = self.ui.clone();
        self.ui.enqueue(move || {
            let Some(host) = weak.upgrade() else {
                return;
            };
            let mut renderer = WinUiRenderer::new(render_ui);
            let child = view.realize(&mut renderer, &env, ()).into_element();
            host.SetChild(&child).expect("Border::SetChild");
        });
    }
}

/// Renders into a `Border`; each update re-renders the child on the UI thread.
pub(crate) fn render_dynamic<C: ChildView<WinUiRenderer>>(
    dynamic: Dynamic<C>,
    env: &Environment,
    renderer: &WinUiRenderer,
) -> WinUiNode {
    let host = Border::new().expect("Border::new");
    let weak = host.downgrade().expect("Border supports weak references");
    let initial_connect = Rc::new(Cell::new(true));
    let stretch_axis = Rc::new(Cell::new(StretchAxis::None));
    let priority = Rc::new(Cell::new(0));

    let node = WinUiDynamicHost {
        weak,
        ui: renderer.ui_thread().clone(),
        env: env.clone(),
        initial_connect: Rc::clone(&initial_connect),
        stretch_axis: Rc::clone(&stretch_axis),
        priority: Rc::clone(&priority),
    };
    node.connect(dynamic);
    initial_connect.set(false);

    WinUiNode::new(
        host.cast().expect("Border is a UIElement"),
        stretch_axis.get(),
    )
    .with_priority(priority.get())
}
