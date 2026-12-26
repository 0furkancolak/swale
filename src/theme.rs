//! One calm, neutral black theme. The names on the left are the kit's.

use std::rc::Rc;

use gpui_kit::{
    App, Hsla,
    component::{ActiveTheme as _, Theme, ThemeMode, ThemeRegistry},
    px, rgb,
};

use crate::connections::ConnectionColor;

const THEME: &str = r##"{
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
    }
  ]
}"##;

pub fn init(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    registry.load_themes_from_str(THEME).expect("the bundled theme is valid");
    let swale = Rc::clone(&registry.themes()["Swale"]);
    Theme::update(cx, |theme| {
        theme.dark_theme = swale;
        // The kit fades the usual highlight until it disappears on this background.
        theme.list.active_highlight = false;
    });
    Theme::change(ThemeMode::Dark, None, cx);
}

pub fn set_font_size(size: u16, cx: &mut App) {
    Theme::update(cx, |theme| theme.font_size = px(size.into()));
}

/// Behind the data, a step darker than the window.
pub fn well() -> Hsla {
    rgb(0x0C0C0C).into()
}

pub fn connection_color(color: ConnectionColor) -> Hsla {
    let color = match color {
        ConnectionColor::Blue => 0x8AB8F5,
        ConnectionColor::Yellow => 0xDDBB82,
        ConnectionColor::Orange => 0xEBA58C,
        ConnectionColor::Pink => 0xF0A5D0,
        ConnectionColor::Purple => 0xC9A5F0,
    };
    rgb(color).into()
}

/// Numbers, so columns of figures stand apart from text.
pub fn number() -> Hsla {
    rgb(0xDDBB82).into()
}

/// Of a value by its type, in the colours that the editor gives the same things.
pub fn value(kind: &str, cx: &App) -> Hsla {
    match kind {
        "string" => rgb(0xEBA58C).into(),
        "number" | "int" | "long" | "double" | "decimal" => number(),
        "bool" => rgb(0xC9A5F0).into(),
        "objectId" | "date" | "timestamp" | "binData" => rgb(0x8AB8F5).into(),
        "null" => faint(),
        _ => cx.theme().foreground,
    }
}

/// Counts, hints and headings that should not compete with names.
pub fn faint() -> Hsla {
    rgb(0x6E6E6E).into()
}
