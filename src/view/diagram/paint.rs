//! Draws the cards and lines that can be seen, and leaves out what is too small to read.

use std::{collections::BTreeSet, rc::Rc};

use gpui_kit::{component::ActiveTheme as _, *};

use super::canvas::Camera;
use crate::{
    diagram::{
        drawing::{Card, Drawing, HEADER_HEIGHT, Mark, PADDING, ROW_HEIGHT, Rect, Socket},
        layout::Point as Place,
        picture::{end_strokes, is_color},
    },
    theme,
};

/// Under this zoom a column is a smudge, so only names of tables are drawn.
const READABLE_ZOOM: f32 = 0.42;
const TITLE_SIZE: f32 = 13.;
const ROW_SIZE: f32 = 12.5;
/// What a name of a table keeps when everything else gets smaller.
const SMALLEST_TITLE: f32 = 9.;
/// A card that shows less than this of its name shows nothing.
const NARROWEST_TITLE: f32 = 30.;
const LINE: u32 = 0x6A6A6A;
/// Lines that have nothing to do with the table that is looked at.
const FADED: f32 = 0.35;

pub struct Look {
    pub drawing: Rc<Drawing>,
    pub camera: Camera,
    pub visible: Rect,
    pub selected: Option<usize>,
    pub hovered: Option<usize>,
    pub found: Rc<BTreeSet<usize>>,
    /// A relation that is being drawn, up to the mouse.
    pub linking: Option<(Socket, Place)>,
}

struct Painter<'a> {
    look: &'a Look,
    origin: Point<Pixels>,
    font: Font,
}

/// A text on one line, up or down centred around `middle`.
struct Text<'a> {
    text: &'a str,
    left: Pixels,
    right: Pixels,
    middle: Pixels,
    size: Pixels,
    color: Hsla,
    is_bold: bool,
    is_struck: bool,
    is_at_right: bool,
}

pub fn paint(look: &Look, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let painter = Painter { look, origin: bounds.origin, font: window.text_style().font() };
    // What is pointed at, or else what was chosen.
    let focus = look.hovered.or(look.selected);
    let is_linked = |line: usize| {
        let line = &look.drawing.lines[line];
        focus.is_some_and(|card| line.from.card == card || line.to.card == card)
    };
    let (linked, others): (Vec<_>, Vec<_>) = (0..look.drawing.lines.len()).partition(|line| is_linked(*line));
    let line_color = Hsla::from(rgb(LINE));
    let opacity = if focus.is_some() { FADED } else { 1. };
    for line in others {
        painter.line(line, line_color.opacity(opacity), window, cx);
    }
    for line in linked {
        painter.line(line, cx.theme().link, window, cx);
    }
    for (position, card) in look.drawing.cards.iter().enumerate() {
        if card.rect().touches(&look.visible) {
            painter.card(position, card, window, cx);
        }
    }
    painter.linking(window, cx);
}

impl Painter<'_> {
    fn zoom(&self) -> f32 {
        self.look.camera.zoom
    }

    fn is_readable(&self) -> bool {
        self.zoom() >= READABLE_ZOOM
    }

    fn scaled(&self, length: f32) -> Pixels {
        px(length * self.zoom())
    }

    fn on_screen(&self, place: Place) -> Point<Pixels> {
        let at = self.look.camera.at;
        self.origin + point(self.scaled(place.x - at.x), self.scaled(place.y - at.y))
    }

    // Lines

    fn line(&self, position: usize, color: Hsla, window: &mut Window, cx: &App) {
        let line = &self.look.drawing.lines[position];
        let path = self.look.drawing.path(position);
        let [start, first, second, end] = path;
        let (left, right) = path
            .iter()
            .fold((f32::MAX, f32::MIN), |(left, right), point| (left.min(point.x), right.max(point.x)));
        let (top, bottom) = (start.y.min(end.y), start.y.max(end.y));
        let size = crate::diagram::layout::Size { width: right - left, height: bottom - top };
        if !(Rect { at: Place { x: left, y: top }, size }).touches(&self.look.visible) {
            return;
        }
        let own_color = line.color.as_deref().and_then(color_of).map(|own| own.opacity(color.a));
        let color = match line.mark {
            Mark::None => own_color.unwrap_or(color),
            mark => mark_color(mark, cx),
        };
        if !self.is_readable() {
            // Level and upright hairlines are plain rectangles, which cost next to nothing.
            for [from, to] in [[start, first], [first, second], [second, end]] {
                let (from, to) = (self.on_screen(from), self.on_screen(to));
                let corner = point(from.x.min(to.x), from.y.min(to.y));
                let extent = size_of(from, to);
                window.paint_quad(fill(Bounds::new(corner, extent), color));
            }
            return;
        }
        let points = path.map(|point| self.on_screen(point));
        let width = px((1.3 * self.zoom()).max(1.));
        let mut stroke = PathBuilder::stroke(width);
        if line.is_dashed || line.mark == Mark::Removed {
            stroke = stroke.dash_array(&[px(5.), px(4.)]);
        }
        stroke.move_to(points[0]);
        for point in &points[1..] {
            stroke.line_to(*point);
        }
        if let Ok(stroke) = stroke.build() {
            window.paint_path(stroke, color);
        }
        let mut signs = PathBuilder::stroke(width);
        let ends = [(start, first, line.is_many_from), (end, second, line.is_many_to)];
        for (at, next, is_many) in ends {
            for [from, to] in end_strokes(at, next, is_many) {
                signs.move_to(self.on_screen(from));
                signs.line_to(self.on_screen(to));
            }
        }
        if let Ok(signs) = signs.build() {
            window.paint_path(signs, color);
        }
    }

    fn linking(&self, window: &mut Window, cx: &App) {
        let Some((from, to)) = self.look.linking else { return };
        let card = &self.look.drawing.cards[from.card];
        let y = card.at.y + HEADER_HEIGHT + ROW_HEIGHT * (from.row as f32 + 0.5);
        let is_to_the_right = to.x > card.at.x + card.size.width / 2.;
        let x = if is_to_the_right { card.rect().right() } else { card.at.x };
        let mut stroke = PathBuilder::stroke(px(1.5));
        stroke.move_to(self.on_screen(Place { x, y }));
        stroke.line_to(self.on_screen(to));
        if let Ok(stroke) = stroke.build() {
            window.paint_path(stroke, cx.theme().link);
        }
    }

    // Cards

    fn card(&self, position: usize, card: &Card, window: &mut Window, cx: &mut App) {
        let look = self.look;
        let colors = cx.theme().colors;
        let bounds = Bounds::new(
            self.on_screen(card.at),
            size(self.scaled(card.size.width), self.scaled(card.size.height)),
        );
        let is_looked_at = look.selected == Some(position) || look.found.contains(&position);
        let border = match card.mark {
            _ if is_looked_at => colors.link,
            Mark::None => colors.input,
            mark => mark_color(mark, cx),
        };
        window.paint_quad(quad(bounds, px(0.), colors.popover, px(1.), border, BorderStyle::Solid));
        let title_color = if card.mark == Mark::None { colors.foreground } else { mark_color(card.mark, cx) };
        if !self.is_readable() {
            self.small_title(card, bounds, title_color, window, cx);
            return;
        }

        let header = Bounds::new(bounds.origin, size(bounds.size.width, self.scaled(HEADER_HEIGHT)));
        let line =
            Bounds::new(point(header.left(), header.bottom() - px(1.)), size(header.size.width, px(1.)));
        let own_color = card.color.as_deref().and_then(color_of);
        window.paint_quad(fill(line, own_color.unwrap_or(border)));
        self.text(
            Text {
                text: &card.title,
                left: header.left() + self.scaled(PADDING),
                right: header.right() - self.scaled(PADDING),
                middle: header.center().y,
                size: self.scaled(TITLE_SIZE),
                color: title_color,
                is_bold: true,
                is_struck: card.mark == Mark::Removed,
                is_at_right: false,
            },
            window,
            cx,
        );
        for (position, row) in card.rows.iter().enumerate() {
            let top = card.at.y + HEADER_HEIGHT + ROW_HEIGHT * position as f32;
            let is_visible = top + ROW_HEIGHT >= look.visible.at.y && top <= look.visible.bottom();
            if !is_visible {
                continue;
            }
            let middle = self.on_screen(Place { x: 0., y: top + ROW_HEIGHT / 2. }).y;
            let mark = if card.mark == Mark::Removed { Mark::Removed } else { row.mark };
            let color = if mark == Mark::None { colors.foreground } else { mark_color(mark, cx) };
            let type_width = self.text(
                Text {
                    text: &row.data_type,
                    left: bounds.left() + self.scaled(card.size.width * 0.4),
                    right: bounds.right() - self.scaled(PADDING),
                    middle,
                    size: self.scaled(ROW_SIZE),
                    color: if mark == Mark::None { colors.muted_foreground } else { color.opacity(0.8) },
                    is_bold: false,
                    is_struck: mark == Mark::Removed,
                    is_at_right: true,
                },
                window,
                cx,
            );
            self.text(
                Text {
                    text: &row.name,
                    left: bounds.left() + self.scaled(PADDING),
                    right: bounds.right() - self.scaled(2. * PADDING) - type_width,
                    middle,
                    size: self.scaled(ROW_SIZE),
                    color,
                    is_bold: row.is_key,
                    is_struck: mark == Mark::Removed,
                    is_at_right: false,
                },
                window,
                cx,
            );
        }
    }

    fn small_title(
        &self,
        card: &Card,
        bounds: Bounds<Pixels>,
        color: Hsla,
        window: &mut Window,
        cx: &mut App,
    ) {
        let gap = px(3.);
        if bounds.size.width < px(NARROWEST_TITLE) || bounds.size.height < px(SMALLEST_TITLE) {
            return;
        }
        let text = Text {
            text: &card.title,
            left: bounds.left() + gap,
            right: bounds.right() - gap,
            middle: (bounds.top() + px(SMALLEST_TITLE)).min(bounds.center().y),
            size: px((TITLE_SIZE * self.zoom()).max(SMALLEST_TITLE)),
            color,
            is_bold: true,
            is_struck: card.mark == Mark::Removed,
            is_at_right: false,
        };
        self.text(text, window, cx);
    }

    /// Cut where its room ends. Returns the width it took.
    fn text(&self, text: Text, window: &mut Window, cx: &mut App) -> Pixels {
        let room = (text.right - text.left).max(px(0.));
        let mut font = self.font.clone();
        if text.is_bold {
            font.weight = FontWeight::SEMIBOLD;
        }
        let strikethrough =
            text.is_struck.then(|| StrikethroughStyle { thickness: px(1.), color: Some(text.color) });
        let run = TextRun {
            len: text.text.len(),
            font,
            color: text.color,
            background_color: None,
            underline: None,
            strikethrough,
        };
        let shaped = window.text_system().shape_line(text.text.to_owned().into(), text.size, &[run], None);
        let width = shaped.width().min(room);
        let line_height = text.size * 1.4;
        let left = if text.is_at_right { text.right - width } else { text.left };
        let origin = point(left, text.middle - line_height / 2.);
        let draw = |window: &mut Window, cx: &mut App| {
            // Fails only for a glyph that no font has, and the rest of the diagram is still worth seeing.
            _ = shaped.paint(origin, line_height, TextAlign::Left, None, window, cx);
        };
        if shaped.width() > room {
            let bounds = Bounds::new(origin, size(room, line_height));
            window.with_content_mask(Some(ContentMask { bounds }), |window| draw(window, cx));
        } else {
            draw(window, cx);
        }
        width
    }
}

/// Blue is new, red is gone, yellow is different.
fn mark_color(mark: Mark, cx: &App) -> Hsla {
    match mark {
        Mark::Added | Mark::None => cx.theme().link,
        Mark::Changed => theme::number(),
        Mark::Removed => cx.theme().danger,
    }
}

fn color_of(text: &str) -> Option<Hsla> {
    is_color(text).then(|| Rgba::try_from(text).ok()).flatten().map(Hsla::from)
}

fn size_of(from: Point<Pixels>, to: Point<Pixels>) -> Size<Pixels> {
    size((from.x - to.x).abs().max(px(1.)), (from.y - to.y).abs().max(px(1.)))
}
