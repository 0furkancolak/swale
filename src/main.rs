// Otherwise Windows opens a console beside the window. `swale mcp` talks over pipes, which work without one.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui_kit::{component::TitleBar, *};
use swale::{assets::SwaleAssets, connections::ConnectionStore, view::Workspace};

fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        // An AI client started this and talks to it, so there is no window.
        Some("mcp") => return swale::mcp::serve(std::env::args().skip(2)),
        Some("--version") => {
            println!("swale {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }
    let store = ConnectionStore::open_default()?;
    let runtime = swale::runtime::build()?;
    gpui_kit::application().with_assets(SwaleAssets).run(move |cx| {
        gpui_kit::init(cx);
        swale::language::init();
        swale::theme::init(cx);
        swale::view::init(cx);
        swale::settings::apply(swale::settings::load(), cx);
        cx.set_global(runtime);
        swale::view::changes_page::clean_up_regularly(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(760.), px(420.))),
            // A Linux desktop finds the name and the icon in the menu entry called like this.
            app_id: Some("swale".into()),
            titlebar: Some(TitlebarOptions {
                // Not drawn in the window. The task bar and the window list show it.
                title: Some("Swale".into()),
                // Centres the window buttons in the 44 px bar, in line with the mark.
                traffic_light_position: Some(point(px(14.), px(14.))),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            swale::theme::follow_system(window);
            cx.new(|cx| Workspace::new(store, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(())
}
