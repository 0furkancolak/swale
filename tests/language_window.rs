//! Language and appearance change at once and are kept: `cargo test --features driver --test language_window`
//! In a process of its own, because the language belongs to the whole program.
#![cfg(feature = "driver")]

use std::fs;

use gpui_kit::{
    AppContext as _, ElementId, Role, TestAppContext, Window, WindowHandle,
    base::Root,
    component::ActiveTheme as _,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{connections::ConnectionStore, settings, settings::Appearance, theme, view::Workspace};

struct Shown<'a> {
    window: WindowHandle<Root>,
    cx: &'a mut TestAppContext,
}

impl Shown<'_> {
    fn act<T>(&mut self, action: impl FnOnce(&mut Window, &mut gpui_kit::App) -> T) -> T {
        let result = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                action(window, cx)
            })
            .unwrap();
        self.cx.run_until_parked();
        result
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        self.act(|window, cx| window.click(id, cx));
    }

    fn has(&mut self, label: &str) -> bool {
        self.act(|window, _| !window.find_all_by_label(label).is_empty())
    }

    fn choose(&mut self, menu: &'static str, label: &str) {
        self.click(menu);
        self.act(|window, cx| {
            let items = window.find_all_by_role(Role::MenuItem);
            let labels: Vec<_> = items.iter().filter_map(|item| item.label().map(str::to_owned)).collect();
            let item = items.iter().find(|item| item.label() == Some(label));
            let item = item.unwrap_or_else(|| panic!("no {label}, only {labels:?}"));
            let id = item.path().last().unwrap().clone();
            window.within("popup-menu").click(id, cx);
        });
    }
}

#[gpui_kit::test]
async fn the_settings_change_language_and_appearance_at_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = std::env::temp_dir().join(format!("swale-language-window-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    // Whatever language this computer has.
    let english = settings::Settings { language: Some("en".into()), ..Default::default() };
    cx.update(|cx| {
        cx.set_global(swale::runtime::build().unwrap());
        gpui_kit::init(cx);
        swale::language::init();
        swale::theme::init(cx);
        swale::view::init(cx);
        settings::apply(english, cx);
    });
    let store = ConnectionStore::in_folder(folder.clone());
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        Root::new(workspace, window, cx)
    });
    let mut shown = Shown { window, cx };
    shown.act(|window, cx| window.press("secondary-,", cx));
    assert!(shown.has("Appearance"));

    shown.choose("language", "Türkçe");
    assert!(shown.has("Görünüm") && !shown.has("Appearance"));
    shown.choose("language", "Deutsch");
    assert!(shown.has("Darstellung") && !shown.has("Görünüm"));
    assert_eq!(settings::load().language.as_deref(), Some("de"));

    let is_dark = |shown: &mut Shown| shown.act(|_, cx| cx.theme().background.l < 0.5);
    assert!(is_dark(&mut shown), "dark is what Swale starts with");
    shown.click("Darstellung");
    shown.choose("appearance", "Hell");
    assert!(!is_dark(&mut shown) && theme::is_light());
    assert_eq!(settings::load().appearance, Appearance::Light);
    shown.choose("appearance", "Dunkel");
    assert!(is_dark(&mut shown) && !theme::is_light());
    // Windows keeps a file that is still open.
    _ = fs::remove_dir_all(folder);
}
