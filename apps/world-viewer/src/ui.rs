//! Small controls shared by the standalone World Viewer window.

use gpui::{App, Div, ElementId, SharedString, Stateful, Window, div, prelude::*, px, rgb};

use crate::theme;

pub(crate) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(28.))
        .px_2p5()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .bg(rgb(theme::SURFACE))
        .hover(|style| style.bg(rgb(theme::HOVER)))
        .child(label.into())
}

pub(crate) fn close_through_gpui(window: &Window, cx: &App) {
    window.on_window_should_close(cx, |window, _| {
        window.remove_window();
        false
    });
}
