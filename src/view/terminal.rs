//! Draws a program in a terminal, and gives it the keys.

use std::{cell::Cell, rc::Rc};

use alacritty_terminal::{
    event::Event as FromProgram,
    index::{Column, Point as Place, Side},
    term::{cell::Flags, point_to_viewport},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use anyhow::Result;
use gpui_kit::{component::ActiveTheme as _, *};

use super::grid::command;
use crate::{
    terminal::{Key, Program, Size, Terminal, bytes_of},
    theme,
};

const KEY_CONTEXT: &str = "SwaleTerminal";
/// Before the first frame says how much room there is.
const FIRST_SIZE: Size = Size { columns: 80, lines: 24 };
const MIN_SIZE: Size = Size { columns: 20, lines: 4 };
const LINE_HEIGHT: f32 = 1.3;

actions!(swale, [CopyFromTerminal, PasteIntoTerminal, TypeTab, TypeBackTab]);

pub fn init(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new(command!("c"), CopyFromTerminal, context),
        KeyBinding::new(command!("v"), PasteIntoTerminal, context),
        // The window would move the focus.
        KeyBinding::new("tab", TypeTab, context),
        KeyBinding::new("shift-tab", TypeBackTab, context),
    ]);
}

/// The program ended by itself. What it wrote stays on screen.
pub struct Ended;

/// Where the cells were drawn last.
#[derive(Clone, Copy, Default)]
struct Layout {
    origin: Point<Pixels>,
    cell: gpui_kit::Size<Pixels>,
}

pub struct TerminalView {
    terminal: Terminal,
    focus: FocusHandle,
    layout: Rc<Cell<Layout>>,
    is_selecting: bool,
    /// Parts of a line that a trackpad scrolled so far.
    scrolled: f32,
    has_ended: bool,
    _reading: Task<()>,
}

impl EventEmitter<Ended> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn start(program: Program, cx: &mut App) -> Result<Entity<Self>> {
        let (terminal, mut events) = Terminal::start(program, FIRST_SIZE)?;
        Ok(cx.new(|cx: &mut Context<Self>| Self {
            terminal,
            focus: cx.focus_handle(),
            layout: Rc::default(),
            is_selecting: false,
            scrolled: 0.,
            has_ended: false,
            _reading: cx.spawn(async move |view, cx| {
                while let Some(event) = events.recv().await {
                    let shown = view.update(cx, |view, cx| {
                        view.on_event(event, cx);
                        // A program that writes a lot is drawn once for all of it.
                        while let Ok(event) = events.try_recv() {
                            view.on_event(event, cx);
                        }
                        cx.notify();
                    });
                    if shown.is_err() {
                        return;
                    }
                }
            }),
        }))
    }

    pub fn has_ended(&self) -> bool {
        self.has_ended
    }

    /// As if the person had pasted the text and pressed Enter.
    pub fn send(&self, text: &str) {
        self.terminal.paste(text);
        self.terminal.type_in("\r");
    }

    fn on_event(&mut self, event: FromProgram, cx: &mut Context<Self>) {
        match event {
            FromProgram::PtyWrite(text) => self.terminal.write(text),
            FromProgram::ClipboardStore(_, text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            // It asks whether the background is dark.
            FromProgram::ColorRequest(index, answer) => {
                let color = if index == NamedColor::Background as usize {
                    theme::well()
                } else if index < 256 {
                    indexed_color(index as u8)
                } else {
                    cx.theme().foreground
                };
                let Rgba { r, g, b, .. } = color.to_rgb();
                let part = |value: f32| (value * 255.).round() as u8;
                self.terminal.write(answer(Rgb { r: part(r), g: part(g), b: part(b) }));
            }
            FromProgram::Exit | FromProgram::ChildExit(_) if !self.has_ended => {
                self.has_ended = true;
                cx.emit(Ended);
            }
            _ => {}
        }
    }

    // shortcut: accents that take two keys, and Chinese or Japanese input, do not arrive. Implement
    // `EntityInputHandler` when someone needs them.
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Keystroke { modifiers, key, key_char } = &event.keystroke;
        if modifiers.platform || self.has_ended {
            return;
        }
        let key = Key {
            name: key,
            text: key_char.as_deref(),
            control: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        if let Some(bytes) = bytes_of(key, self.terminal.uses_application_keys()) {
            self.terminal.type_in(bytes);
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        match self.terminal.selected_text() {
            Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            // The same keys stop a program there.
            None if !cfg!(target_os = "macos") => self.terminal.type_in("\x03"),
            None => {}
        }
    }

    /// The cell under the mouse, and the half of it.
    fn cell_at(&self, position: Point<Pixels>) -> (Place<usize>, Side) {
        let Layout { origin, cell } = self.layout.get();
        let columns = ((position.x - origin.x) / cell.width).max(0.);
        let lines = ((position.y - origin.y) / cell.height).max(0.);
        let size = self.terminal.size();
        let place = Place::new(
            (lines as usize).min(size.lines - 1),
            Column((columns as usize).min(size.columns - 1)),
        );
        (place, if columns.fract() < 0.5 { Side::Left } else { Side::Right })
    }

    fn on_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let height = self.layout.get().cell.height;
        if height <= px(0.) {
            return;
        }
        self.scrolled += event.delta.pixel_delta(height).y / height;
        let lines = self.scrolled.trunc();
        self.scrolled -= lines;
        if lines != 0. {
            let (place, _) = self.cell_at(event.position);
            self.terminal.scroll(lines as i32, place.column.0, place.line);
            cx.notify();
        }
    }
}

/// Text that is drawn at once: it starts in one column and looks the same to its end.
struct Piece {
    line: usize,
    column: usize,
    /// In cells.
    width: usize,
    text: String,
    look: Look,
}

#[derive(Clone, Copy, PartialEq)]
struct Look {
    color: Hsla,
    background: Option<Hsla>,
    is_bold: bool,
    is_italic: bool,
    is_underlined: bool,
    is_struck: bool,
}

struct Picture {
    pieces: Vec<Piece>,
    cursor: Option<(Place<usize>, CursorShape)>,
}

/// Reads the screen. Empty cells without a colour give nothing.
fn picture(terminal: &Terminal, cx: &App) -> Picture {
    let selected = cx.theme().selection;
    terminal.with_screen(|screen| {
        let content = screen.renderable_content();
        let mut pieces: Vec<Piece> = Vec::new();
        for cell in content.display_iter {
            let Some(place) = point_to_viewport(content.display_offset, cell.point) else { continue };
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let mut color = color_of(cell.fg, cx);
            let mut background =
                (cell.bg != Color::Named(NamedColor::Background)).then(|| color_of(cell.bg, cx));
            if cell.flags.contains(Flags::INVERSE) {
                (color, background) = (background.unwrap_or(theme::well()), Some(color));
            }
            if cell.flags.contains(Flags::DIM) {
                color = color.opacity(0.6);
            }
            if content.selection.is_some_and(|range| range.contains(cell.point)) {
                background = Some(selected);
            }
            let is_hidden = cell.flags.contains(Flags::HIDDEN);
            let look = Look {
                color,
                background,
                is_bold: cell.flags.contains(Flags::BOLD),
                is_italic: cell.flags.contains(Flags::ITALIC),
                is_underlined: cell.flags.intersects(Flags::ALL_UNDERLINES),
                is_struck: cell.flags.contains(Flags::STRIKEOUT),
            };
            let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
            let is_nothing = (cell.c == ' ' || is_hidden) && background.is_none() && !look.is_underlined;
            if is_nothing {
                continue;
            }
            let mut text = String::from(if is_hidden { ' ' } else { cell.c });
            text.extend(cell.zerowidth().into_iter().flatten());
            let width = if is_wide { 2 } else { 1 };
            let column = place.column.0;
            // Only plain letters are sure to be as wide as their cell, so anything else gets its own place.
            let is_plain = |text: &str| text.is_ascii();
            match pieces.last_mut() {
                Some(last)
                    if last.line == place.line
                        && last.column + last.width == column
                        && last.look == look
                        && is_plain(&last.text)
                        && is_plain(&text) =>
                {
                    last.text.push_str(&text);
                    last.width += width;
                }
                _ => pieces.push(Piece { line: place.line, column, width, text, look }),
            }
        }
        let cursor = point_to_viewport(content.display_offset, content.cursor.point)
            .filter(|_| content.cursor.shape != CursorShape::Hidden)
            .map(|place| (place, content.cursor.shape));
        Picture { pieces, cursor }
    })
}

fn color_of(color: Color, cx: &App) -> Hsla {
    match color {
        Color::Spec(Rgb { r, g, b }) => rgb(u32::from_be_bytes([0, r, g, b])).into(),
        Color::Indexed(index) => indexed_color(index),
        Color::Named(name) => match name {
            NamedColor::Background => theme::well(),
            NamedColor::DimForeground => cx.theme().muted_foreground,
            _ if (name as usize) < 16 => indexed_color(name as u8),
            _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                .contains(&(name as usize)) =>
            {
                indexed_color((name as usize - NamedColor::DimBlack as usize) as u8).opacity(0.6)
            }
            _ => cx.theme().foreground,
        },
    }
}

/// The first sixteen are Swale's own. The others are the same in every terminal.
fn indexed_color(index: u8) -> Hsla {
    const ON_DARK: [u32; 16] = [
        0x1A1A1A, 0xF08C8C, 0xA9CFA0, 0xDDBB82, 0x8AB8F5, 0xC9A5F0, 0x8FCFD6, 0xD6D6D6, //
        0x6E6E6E, 0xF5A9A9, 0xC0DDB8, 0xE8CD9F, 0xA9CBF8, 0xD9BFF5, 0xACDDE2, 0xF2F2F2,
    ];
    // White is a grey here, because programs write with it.
    const ON_LIGHT: [u32; 16] = [
        0x1A1A1A, 0xB92B27, 0x2E6B22, 0x825500, 0x1F5FBF, 0x7A3FB8, 0x146A80, 0x616161, //
        0x737373, 0xA3201C, 0x255A1B, 0x6E4800, 0x174C9B, 0x65309C, 0x0F566A, 0x4A4A4A,
    ];
    let own = if theme::is_light() { ON_LIGHT } else { ON_DARK };
    let color = match index {
        0..=15 => own[index as usize],
        // A cube of six steps for red, green and blue.
        16..=231 => {
            let index = u32::from(index) - 16;
            let step = |part: u32| if part == 0 { 0 } else { 55 + part * 40 };
            step(index / 36) << 16 | step(index / 6 % 6) << 8 | step(index % 6)
        }
        232..=255 => (8 + (u32::from(index) - 232) * 10) * 0x010101,
    };
    rgb(color).into()
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let is_focused = self.focus.is_focused(window);
        let family = cx.theme().mono_font_family.clone();
        let font_size = cx.theme().font_size * 0.875;
        let has_ended = self.has_ended;
        let screen = canvas(
            move |bounds, _, cx| {
                let text_system = cx.text_system().clone();
                let font_id = text_system.resolve_font(&font(family.clone()));
                let width = text_system.ch_advance(font_id, font_size).unwrap_or(font_size * 0.6);
                let cell = size(width, (font_size * LINE_HEIGHT).round());
                let room = Size {
                    columns: ((bounds.size.width / cell.width) as usize).max(MIN_SIZE.columns),
                    lines: ((bounds.size.height / cell.height) as usize).max(MIN_SIZE.lines),
                };
                view.update(cx, |view, _| {
                    view.terminal.resize(room);
                    view.layout.set(Layout { origin: bounds.origin, cell });
                });
                (picture(&view.read(cx).terminal, cx), cell, family)
            },
            move |bounds, (picture, cell, family), window, cx| {
                let at = |line: usize, column: usize| {
                    bounds.origin + point(cell.width * column as f32, cell.height * line as f32)
                };
                let text_system = window.text_system().clone();
                for Piece { line, column, width, text, look } in picture.pieces {
                    let origin = at(line, column);
                    if let Some(background) = look.background {
                        let covered = size(cell.width * width as f32, cell.height);
                        window.paint_quad(fill(Bounds::new(origin, covered), background));
                    }
                    let mut font = font(family.clone());
                    if look.is_bold {
                        font.weight = FontWeight::BOLD;
                    }
                    if look.is_italic {
                        font.style = FontStyle::Italic;
                    }
                    let run = TextRun {
                        len: text.len(),
                        font,
                        color: look.color,
                        background_color: None,
                        underline: look.is_underlined.then(|| UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: false,
                        }),
                        strikethrough: look
                            .is_struck
                            .then(|| StrikethroughStyle { thickness: px(1.), color: None }),
                    };
                    let shaped = text_system.shape_line(text.into(), font_size, &[run], None);
                    _ = shaped.paint(origin, cell.height, TextAlign::Left, None, window, cx);
                }
                if let Some((place, shape)) = picture.cursor.filter(|_| !has_ended) {
                    let color = cx.theme().foreground;
                    let cursor = Bounds::new(at(place.line, place.column.0), cell);
                    match shape {
                        _ if !is_focused => window.paint_quad(outline(cursor, color, BorderStyle::Solid)),
                        CursorShape::Beam => {
                            let bar = Bounds::new(cursor.origin, size(px(2.), cell.height));
                            window.paint_quad(fill(bar, color));
                        }
                        CursorShape::Underline => {
                            let foot = cursor.origin + point(px(0.), cell.height - px(2.));
                            window.paint_quad(fill(Bounds::new(foot, size(cell.width, px(2.))), color));
                        }
                        _ => window.paint_quad(fill(cursor, color.opacity(0.5))),
                    }
                }
            },
        );
        div()
            .id("terminal")
            .test_support()
            .size_full()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .bg(theme::well())
            .overflow_hidden()
            .p_2()
            .cursor_text()
            .on_action(cx.listener(|view, _: &CopyFromTerminal, _, cx| view.copy(cx)))
            .on_action(cx.listener(|view, _: &PasteIntoTerminal, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    view.terminal.paste(&text);
                }
            }))
            .on_action(cx.listener(|view, _: &TypeTab, _, _| view.terminal.type_in("\t")))
            .on_action(cx.listener(|view, _: &TypeBackTab, _, _| view.terminal.type_in("\x1b[Z")))
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.focus.focus(window, cx);
                    let (cell, side) = view.cell_at(event.position);
                    view.terminal.select_from(cell, side);
                    view.is_selecting = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                if view.is_selecting && event.pressed_button == Some(MouseButton::Left) {
                    let (cell, side) = view.cell_at(event.position);
                    view.terminal.select_to(cell, side);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|view, _, _, _| view.is_selecting = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|view, _, _, _| view.is_selecting = false))
            .on_scroll(cx.listener(|view, event, _, cx| view.on_scroll(event, cx)))
            .child(screen.size_full())
    }
}
