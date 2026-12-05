#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod text_field;
mod theme;
mod ui;
mod world;

use gpui::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

use world::{ConfigSource, WorldViewer};

fn main() {
    env_logger::init();
    let source = match ConfigSource::from_args(std::env::args().skip(1)) {
        Ok(source) => source,
        Err(error) => {
            eprintln!("World Viewer: {error}");
            std::process::exit(2);
        }
    };
    gpui_platform::application().run(move |cx| {
        let source = source.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(800.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("World Viewer — Leonida Forge".into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(760.), px(460.))),
            ..Default::default()
        };
        let window = cx.open_window(options, move |window, cx| {
            ui::close_through_gpui(window, cx);
            let viewer = cx.new(|cx| WorldViewer::new(source, cx));
            viewer.read(cx).focus_handle().clone().focus(window, cx);
            viewer
        });
        let window_id = match window {
            Ok(window) => window.window_id(),
            Err(error) => {
                log::error!("failed to open World Viewer: {error}");
                cx.quit();
                return;
            }
        };
        cx.on_window_closed(move |cx, closed| {
            if closed == window_id || cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
