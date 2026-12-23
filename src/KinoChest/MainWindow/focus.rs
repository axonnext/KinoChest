//! Whether the keys still go anywhere. A control can go away while it has the focus, as Scan does
//! once a scan begins, and the dialog in front then takes the keys back (see `ModalScrim`).

use super::bindings::{FocusHistory, MainWindow};
use slint::ComponentHandle;
use slint::private_unstable_api::re_exports::{WindowInner, WindowKind};

pub(crate) fn watch_focus(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.global::<FocusHistory>().on_lost(move || {
        weak.upgrade().is_some_and(|ui| {
            let window = WindowInner::from_pub(ui.window());
            // An open menu or list has the keys, and gives them back when it closes. A name shown
            // over a title never takes them.
            let taken = window
                .active_popups()
                .iter()
                .any(|popup| !matches!(popup.window_kind, WindowKind::ToolTip));
            !taken && window.focus_item.borrow().upgrade().is_none()
        })
    });
}
