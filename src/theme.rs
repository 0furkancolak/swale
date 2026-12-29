//! One calm, neutral theme, in black and in white. The names on the left are the kit's.

use std::{
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

use gpui_kit::{
    App, Hsla, Window,
    component::{ActiveTheme as _, Theme, ThemeMode, ThemeRegistry},
    px, rgb,
};

use crate::{
    connections::ConnectionColor,
    settings::{Appearance, Settings},
};

const THEMES: &str = r##"{
  "name": "Swale",
  "themes": [
    {
      "name": "Swale",
      "mode": "dark",
      "font.size": 14,
      "radius": 0,
      "radius.lg": 0,
      "shadow": false,
      "colors": {
        "background": "#121212", "foreground": "#F2F2F2",
        "border": "#262626", "input.border": "#2E2E2E", "ring": "#8AB8F5",
        "muted.background": "#1A1A1A", "muted.foreground": "#9A9A9A",
        "primary.background": "#EDEDED", "primary.foreground": "#121212",
        "primary.hover.background": "#FFFFFF", "primary.active.background": "#D6D6D6",
        "secondary.background": "#1A1A1A", "secondary.foreground": "#F2F2F2",
        "secondary.hover.background": "#222222", "secondary.active.background": "#2A2A2A",
        "accent.background": "#242424", "accent.foreground": "#F2F2F2",
        "overlay": "#000000A6", "popover.background": "#181818", "popover.foreground": "#F2F2F2",
        "sidebar.background": "#121212", "sidebar.border": "#262626", "sidebar.foreground": "#F2F2F2",
        "title_bar.background": "#121212", "title_bar.border": "#262626",
        "list.active.background": "#242424", "list.active.border": "#242424", "list.hover.background": "#1B1B1B",
        "table.background": "#0C0C0C", "table.head.background": "#0C0C0C", "table.head.foreground": "#9A9A9A",
        "table.row.border": "#1A1A1A", "table.hover.background": "#151515",
        "table.active.background": "#242424", "table.active.border": "#8AB8F5",
        "selection.background": "#8AB8F540", "link": "#8AB8F5",
        "scrollbar.background": "#00000000",
        "scrollbar.thumb.background": "#FFFFFF26", "scrollbar.thumb.hover.background": "#FFFFFF40",
        "danger.background": "#F08C8C"
      },
      "highlight": {
        "editor.background": "#121212", "editor.foreground": "#F2F2F2",
        "editor.active_line.background": "#171717",
        "editor.line_number": "#5C5C5C", "editor.active_line_number": "#9A9A9A",
        "syntax": {
          "keyword": { "color": "#C9A5F0" }, "operator": { "color": "#9A9A9A" },
          "function": { "color": "#8AB8F5" }, "type": { "color": "#8FCFD6" },
          "string": { "color": "#EBA58C" }, "number": { "color": "#DDBB82" },
          "boolean": { "color": "#DDBB82" }, "constant": { "color": "#DDBB82" },
          "attribute": { "color": "#C9A5F0" }, "variable": { "color": "#F2F2F2" },
          "property": { "color": "#8AB8F5" }, "punctuation": { "color": "#9A9A9A" },
          "comment": { "color": "#7A7A7A" }
        }
      }
    },
    {
      "name": "Swale Light",
      "mode": "light",
      "font.size": 14,
      "radius": 0,
      "radius.lg": 0,
      "shadow": false,
      "colors": {
        "background": "#F3F3F3", "foreground": "#1A1A1A",
        "border": "#DADADA", "input.border": "#CACACA", "ring": "#1F5FBF",
        "muted.background": "#EAEAEA", "muted.foreground": "#616161",
        "primary.background": "#1F1F1F", "primary.foreground": "#FFFFFF",
        "primary.hover.background": "#000000", "primary.active.background": "#3A3A3A",
        "secondary.background": "#EAEAEA", "secondary.foreground": "#1A1A1A",
        "secondary.hover.background": "#E2E2E2", "secondary.active.background": "#D8D8D8",
        "accent.background": "#E2E2E2", "accent.foreground": "#1A1A1A",
        "overlay": "#00000059", "popover.background": "#FBFBFB", "popover.foreground": "#1A1A1A",
        "sidebar.background": "#F3F3F3", "sidebar.border": "#DADADA", "sidebar.foreground": "#1A1A1A",
        "title_bar.background": "#F3F3F3", "title_bar.border": "#DADADA",
        "list.active.background": "#E0E0E0", "list.active.border": "#E0E0E0", "list.hover.background": "#EAEAEA",
        "table.background": "#FFFFFF", "table.head.background": "#FFFFFF", "table.head.foreground": "#616161",
        "table.row.border": "#ECECEC", "table.hover.background": "#F6F6F6",
        "table.active.background": "#E8E8E8", "table.active.border": "#1F5FBF",
        "selection.background": "#1F5FBF33", "link": "#1F5FBF",
        "scrollbar.background": "#FFFFFF00",
        "scrollbar.thumb.background": "#00000026", "scrollbar.thumb.hover.background": "#00000040",
        "danger.background": "#B92B27"
      },
      "highlight": {
        "editor.background": "#F3F3F3", "editor.foreground": "#1A1A1A",
        "editor.active_line.background": "#ECECEC",
        "editor.line_number": "#8C8C8C", "editor.active_line_number": "#616161",
        "syntax": {
          "keyword": { "color": "#7A3FB8" }, "operator": { "color": "#616161" },
          "function": { "color": "#1F5FBF" }, "type": { "color": "#146A80" },
          "string": { "color": "#A3401C" }, "number": { "color": "#825500" },
          "boolean": { "color": "#825500" }, "constant": { "color": "#825500" },
          "attribute": { "color": "#7A3FB8" }, "variable": { "color": "#1A1A1A" },
          "property": { "color": "#1F5FBF" }, "punctuation": { "color": "#616161" },
          "comment": { "color": "#737373" }
        }
      }
    }
  ]
}"##;

static IS_LIGHT: AtomicBool = AtomicBool::new(false);

pub fn init(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    registry.load_themes_from_str(THEMES).expect("the bundled themes are valid");
    let dark = Rc::clone(&registry.themes()["Swale"]);
    let light = Rc::clone(&registry.themes()["Swale Light"]);
    Theme::update(cx, |theme| {
        theme.dark_theme = dark;
        theme.light_theme = light;
        // The kit fades the usual highlight until it disappears on this background.
        theme.list.active_highlight = false;
    });
    change(ThemeMode::Dark, cx);
}

pub fn show(appearance: Appearance, font_size: u16, cx: &mut App) {
    match appearance {
        Appearance::Dark => change(ThemeMode::Dark, cx),
        Appearance::Light => change(ThemeMode::Light, cx),
        Appearance::System => change(cx.window_appearance(), cx),
    }
    // After the mode, because a theme brings its own size.
    Theme::update(cx, |theme| theme.font_size = px(font_size.into()));
}

/// Shows the other appearance as soon as the system does, when that is what the settings say.
pub fn follow_system(window: &mut Window) {
    let changed = window.observe_window_appearance(|_, cx| {
        let settings = cx.global::<Settings>();
        let (appearance, font_size) = (settings.appearance, settings.font_size);
        if appearance == Appearance::System {
            show(appearance, font_size, cx);
        }
    });
    changed.detach();
}

fn change(mode: impl Into<ThemeMode>, cx: &mut App) {
    let mode = mode.into();
    IS_LIGHT.store(!mode.is_dark(), Ordering::Relaxed);
    Theme::change(mode, None, cx);
}

pub fn is_light() -> bool {
    IS_LIGHT.load(Ordering::Relaxed)
}

/// One of two colours. The one for light has to be dark enough to read on white.
fn either(dark: u32, light: u32) -> Hsla {
    rgb(if is_light() { light } else { dark }).into()
}

/// Behind the data: a step darker than the window, or white in a light one.
pub fn well() -> Hsla {
    either(0x0C0C0C, 0xFFFFFF)
}

pub fn connection_color(color: ConnectionColor) -> Hsla {
    match color {
        ConnectionColor::Blue => either(0x8AB8F5, 0x2F73D0),
        ConnectionColor::Yellow => either(0xDDBB82, 0xB07F14),
        ConnectionColor::Orange => either(0xEBA58C, 0xCB5A2C),
        ConnectionColor::Pink => either(0xF0A5D0, 0xC24490),
        ConnectionColor::Purple => either(0xC9A5F0, 0x8A50C8),
    }
}

/// Numbers, so columns of figures stand apart from text.
pub fn number() -> Hsla {
    either(0xDDBB82, 0x825500)
}

/// Of a value by its type, in the colours that the editor gives the same things.
pub fn value(kind: &str, cx: &App) -> Hsla {
    match kind {
        "string" => either(0xEBA58C, 0xA3401C),
        "number" | "int" | "long" | "double" | "decimal" => number(),
        "bool" => either(0xC9A5F0, 0x7A3FB8),
        "objectId" | "date" | "timestamp" | "binData" => either(0x8AB8F5, 0x1F5FBF),
        "null" => faint(),
        _ => cx.theme().foreground,
    }
}

/// Counts, hints and headings that should not compete with names.
pub fn faint() -> Hsla {
    either(0x6E6E6E, 0x6E6E6E)
}

/// The bar that shows a share of something.
pub fn share() -> Hsla {
    either(0x4A4A4A, 0xB4B4B4)
}

/// Between two tables of a diagram.
pub fn relation() -> Hsla {
    either(0x6A6A6A, 0x8C8C8C)
}
