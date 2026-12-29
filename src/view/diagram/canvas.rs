//! The surface with the cards and lines: moving around, zooming, dragging, and which table is looked at.

use std::{collections::BTreeSet, rc::Rc, time::Duration, time::Instant};

use gpui_kit::{component::ActiveTheme as _, *};

use super::paint::{Look, paint};
use crate::diagram::{
    drawing::{Drawing, HEADER_HEIGHT, ROW_HEIGHT, Rect, Socket},
    layout::{Point as Place, Size as Extent},
    model::Name,
};

const ZOOMS: std::ops::RangeInclusive<f32> = 0.05..=2.;
/// Around the drawing when all of it is shown.
const FIT_MARGIN: f32 = 32.;
/// A mouse wheel counts in lines.
const WHEEL_LINE: Pixels = px(40.);
/// Less than this is a click with an unsteady hand.
const DRAG_START: f32 = 3.;

pub enum CanvasEvent {
    /// The person put a table elsewhere.
    Moved,
    /// The person drew a line from one column to another.
    Linked {
        from: (Name, String),
        to: (Name, String),
    },
    /// Pressed twice.
    Opened(Name),
    /// The keys for undo and redo. The canvas has nothing to undo itself.
    Undo,
    Redo,
}

/// What part of the drawing is shown, and how large.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The point of the drawing in the top left corner.
    pub at: Place,
    pub zoom: f32,
}

impl Camera {
    pub fn to_drawing(self, from_corner: Point<Pixels>) -> Place {
        Place {
            x: self.at.x + from_corner.x.as_f32() / self.zoom,
            y: self.at.y + from_corner.y.as_f32() / self.zoom,
        }
    }

    fn zoom_around(&mut self, from_corner: Point<Pixels>, zoom: f32) {
        let kept = self.to_drawing(from_corner);
        self.zoom = zoom.clamp(*ZOOMS.start(), *ZOOMS.end());
        let moved = self.to_drawing(from_corner);
        self.at.x += kept.x - moved.x;
        self.at.y += kept.y - moved.y;
    }
}

enum Gesture {
    None,
    Panning { last: Point<Pixels> },
    Moving { card: usize, grabbed: Place, start: Place, has_moved: bool },
    Linking { from: Socket, to: Place },
}

pub struct Canvas {
    drawing: Rc<Drawing>,
    camera: Camera,
    bounds: Bounds<Pixels>,
    /// All of it is shown as soon as the size of the window is known.
    fits_next: bool,
    selected: Option<Name>,
    hovered: Option<usize>,
    found: Rc<BTreeSet<usize>>,
    /// Which one of the found cards is in the middle.
    shown_find: usize,
    gesture: Gesture,
    /// Dragging from a column draws a relation.
    can_link: bool,
    focus_handle: FocusHandle,
    last_paint: Duration,
}

impl EventEmitter<CanvasEvent> for Canvas {}

impl Focusable for Canvas {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Canvas {
    pub fn new(drawing: Drawing, can_link: bool, cx: &mut Context<Self>) -> Self {
        Self {
            drawing: Rc::new(drawing),
            camera: Camera { at: Place::default(), zoom: 1. },
            bounds: Bounds::default(),
            fits_next: true,
            selected: None,
            hovered: None,
            found: Rc::default(),
            shown_find: 0,
            gesture: Gesture::None,
            can_link,
            focus_handle: cx.focus_handle(),
            last_paint: Duration::ZERO,
        }
    }

    pub fn drawing(&self) -> &Rc<Drawing> {
        &self.drawing
    }

    pub fn zoom(&self) -> f32 {
        self.camera.zoom
    }

    pub fn selected(&self) -> Option<&Name> {
        self.selected.as_ref()
    }

    /// Where a row of a card is on screen, or its header without a row. For tests.
    pub fn on_screen(&self, name: &Name, row: Option<usize>) -> Option<Point<Pixels>> {
        let card = self.drawing.cards.iter().find(|card| card.name == *name)?;
        let down = row.map_or(HEADER_HEIGHT / 2., |row| HEADER_HEIGHT + ROW_HEIGHT * (row as f32 + 0.5));
        let (at, zoom) = (self.camera.at, self.camera.zoom);
        let right = card.at.x + card.size.width / 2.;
        Some(self.bounds.origin + point(px((right - at.x) * zoom), px((card.at.y + down - at.y) * zoom)))
    }

    /// How long the last frame took to draw. For tests.
    pub fn last_paint(&self) -> Duration {
        self.last_paint
    }

    /// Shows another drawing at the same place and size.
    pub fn set_drawing(&mut self, drawing: Drawing, cx: &mut Context<Self>) {
        let was_empty = self.drawing.cards.is_empty();
        self.fits_next |= was_empty;
        self.drawing = Rc::new(drawing);
        self.hovered = None;
        self.found = Rc::default();
        // It names a card of the drawing that is gone.
        self.gesture = Gesture::None;
        cx.notify();
    }

    pub fn arrange(&mut self, cx: &mut Context<Self>) {
        Rc::make_mut(&mut self.drawing).arrange();
        self.fits_next = true;
        cx.emit(CanvasEvent::Moved);
        cx.notify();
    }

    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.fits_next = true;
        cx.notify();
    }

    pub fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let middle = point(self.bounds.size.width / 2., self.bounds.size.height / 2.);
        self.camera.zoom_around(middle, self.camera.zoom * factor);
        cx.notify();
    }

    pub fn select(&mut self, name: Option<Name>, cx: &mut Context<Self>) {
        self.selected = name;
        cx.notify();
    }

    /// Marks tables whose name or column holds the text, and shows the first. Returns how many there are.
    pub fn find(&mut self, text: &str, cx: &mut Context<Self>) -> usize {
        let text = text.trim().to_lowercase();
        let holds = |name: &str| name.to_lowercase().contains(&text);
        let cards = self.drawing.cards.iter().enumerate();
        let found = cards.filter(|(_, card)| {
            !text.is_empty() && (holds(&card.title) || card.rows.iter().any(|row| holds(&row.name)))
        });
        // A table that has the name itself is meant more often than one with such a column.
        let mut found: Vec<_> = found.map(|(position, card)| (!holds(&card.title), position)).collect();
        found.sort_unstable();
        let first = found.first().map(|(_, position)| *position);
        self.found = Rc::new(found.into_iter().map(|(_, position)| position).collect());
        self.shown_find =
            first.and_then(|first| self.found.iter().position(|found| *found == first)).unwrap_or(0);
        if let Some(first) = first {
            self.reveal(first);
        }
        cx.notify();
        self.found.len()
    }

    pub fn find_next(&mut self, cx: &mut Context<Self>) {
        if !self.found.is_empty() {
            self.shown_find = (self.shown_find + 1) % self.found.len();
            if let Some(card) = self.found.iter().nth(self.shown_find).copied() {
                self.reveal(card);
            }
            cx.notify();
        }
    }

    pub fn show_table(&mut self, name: &Name, cx: &mut Context<Self>) {
        if let Some(card) = self.drawing.cards.iter().position(|card| card.name == *name) {
            self.reveal(card);
            self.select(Some(name.clone()), cx);
        }
    }

    /// Brings a card to the middle, large enough to read.
    fn reveal(&mut self, card: usize) {
        self.camera.zoom = self.camera.zoom.max(0.8);
        let rect = self.drawing.cards[card].rect();
        let (width, height) = (
            self.bounds.size.width.as_f32() / self.camera.zoom,
            self.bounds.size.height.as_f32() / self.camera.zoom,
        );
        self.camera.at = Place {
            x: rect.at.x + rect.size.width / 2. - width / 2.,
            // The top of a card that is higher than the window.
            y: (rect.at.y + rect.size.height / 2. - height / 2.).min(rect.at.y - FIT_MARGIN),
        };
        self.fits_next = false;
    }

    fn fit_now(&mut self) {
        self.fits_next = false;
        let Some(all) = self.drawing.bounds() else { return };
        let (width, height) = (self.bounds.size.width.as_f32(), self.bounds.size.height.as_f32());
        let room = |full: f32, needed: f32| (full - 2. * FIT_MARGIN).max(1.) / needed.max(1.);
        let zoom = room(width, all.size.width).min(room(height, all.size.height));
        self.camera.zoom = zoom.clamp(*ZOOMS.start(), 1.);
        self.camera.at = Place {
            x: all.at.x + all.size.width / 2. - width / 2. / self.camera.zoom,
            y: all.at.y + all.size.height / 2. - height / 2. / self.camera.zoom,
        };
    }

    // Mouse and keys

    fn from_corner(&self, position: Point<Pixels>) -> Point<Pixels> {
        position - self.bounds.origin
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let place = self.camera.to_drawing(self.from_corner(event.position));
        let Some(card) = self.drawing.card_at(place) else {
            self.selected = None;
            self.gesture = Gesture::Panning { last: event.position };
            cx.notify();
            return;
        };
        let (name, at) = (self.drawing.cards[card].name.clone(), self.drawing.cards[card].at);
        if event.click_count == 2 {
            cx.emit(CanvasEvent::Opened(name.clone()));
        }
        self.selected = Some(name);
        let row = self.drawing.cards[card].row_at(place).filter(|_| self.can_link);
        self.gesture = match row {
            Some(row) => Gesture::Linking { from: Socket { card, row }, to: place },
            None => {
                let grabbed = Place { x: place.x - at.x, y: place.y - at.y };
                Gesture::Moving { card, grabbed, start: place, has_moved: false }
            }
        };
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, is_inside: bool, cx: &mut Context<Self>) {
        let place = self.camera.to_drawing(self.from_corner(event.position));
        let zoom = self.camera.zoom;
        match &mut self.gesture {
            Gesture::None => {
                let hovered = if is_inside { self.drawing.card_at(place) } else { None };
                if hovered == self.hovered {
                    return;
                }
                self.hovered = hovered;
            }
            // The button was let go outside the window.
            _ if !event.dragging() => self.gesture = Gesture::None,
            Gesture::Panning { last } => {
                let moved = event.position - *last;
                *last = event.position;
                self.camera.at.x -= moved.x.as_f32() / zoom;
                self.camera.at.y -= moved.y.as_f32() / zoom;
            }
            Gesture::Moving { card, grabbed, start, has_moved } => {
                let distance = (place.x - start.x).abs().max((place.y - start.y).abs()) * zoom;
                if !*has_moved && distance < DRAG_START {
                    return;
                }
                *has_moved = true;
                let at = Place { x: (place.x - grabbed.x).round(), y: (place.y - grabbed.y).round() };
                Rc::make_mut(&mut self.drawing).cards[*card].at = at;
            }
            Gesture::Linking { to, .. } => *to = place,
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, cx: &mut Context<Self>) {
        match std::mem::replace(&mut self.gesture, Gesture::None) {
            Gesture::None => return,
            Gesture::Moving { has_moved: true, .. } => cx.emit(CanvasEvent::Moved),
            Gesture::Linking { from, to } => {
                let target = self.drawing.card_at(to).and_then(|card| {
                    let row = self.drawing.cards[card].row_at(to)?;
                    Some(Socket { card, row })
                });
                if let Some(to) = target.filter(|to| *to != from) {
                    let end = |socket: Socket| {
                        let card = &self.drawing.cards[socket.card];
                        (card.name.clone(), card.rows[socket.row].name.clone())
                    };
                    cx.emit(CanvasEvent::Linked { from: end(from), to: end(to) });
                }
            }
            Gesture::Panning { .. } | Gesture::Moving { .. } => {}
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let moved = event.delta.pixel_delta(WHEEL_LINE);
        if event.modifiers.secondary(cx) {
            let factor = (moved.y.as_f32() * 0.005).exp();
            self.camera.zoom_around(self.from_corner(event.position), self.camera.zoom * factor);
        } else {
            self.camera.at.x -= moved.x.as_f32() / self.camera.zoom;
            self.camera.at.y -= moved.y.as_f32() / self.camera.zoom;
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.camera.zoom_around(self.from_corner(event.position), self.camera.zoom * (1. + event.delta));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        const STEP: f32 = 80.;
        let step = STEP / self.camera.zoom;
        let has_command = event.keystroke.modifiers.secondary(cx);
        match (event.keystroke.key.as_str(), has_command) {
            ("left", false) => self.camera.at.x -= step,
            ("right", false) => self.camera.at.x += step,
            ("up", false) => self.camera.at.y -= step,
            ("down", false) => self.camera.at.y += step,
            ("=" | "+", true) => return self.zoom_by(1.25, cx),
            ("-", true) => return self.zoom_by(0.8, cx),
            ("0", true) => return self.fit(cx),
            ("z", true) if event.keystroke.modifiers.shift => cx.emit(CanvasEvent::Redo),
            ("z", true) => cx.emit(CanvasEvent::Undo),
            ("escape", false) => self.selected = None,
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    // Drawing

    /// Everything one frame needs, so that nothing is borrowed while it is drawn.
    fn look(&mut self, bounds: Bounds<Pixels>) -> Look {
        self.bounds = bounds;
        if self.fits_next {
            self.fit_now();
        }
        let position_of = |name: &Name| self.drawing.cards.iter().position(|card| card.name == *name);
        let camera = self.camera;
        let visible = Rect {
            at: camera.at,
            size: Extent {
                width: bounds.size.width.as_f32() / camera.zoom,
                height: bounds.size.height.as_f32() / camera.zoom,
            },
        };
        Look {
            drawing: self.drawing.clone(),
            camera,
            visible,
            selected: self.selected.as_ref().and_then(position_of),
            // While something is dragged the lines stay as they are.
            hovered: self.hovered.filter(|_| matches!(self.gesture, Gesture::None)),
            found: self.found.clone(),
            linking: match self.gesture {
                Gesture::Linking { from, to } => Some((from, to)),
                _ => None,
            },
        }
    }
}

impl Render for Canvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (measured, drawn) = (cx.entity(), cx.entity());
        let surface = canvas(
            move |bounds, window, cx| {
                let look = measured.update(cx, |canvas, _| canvas.look(bounds));
                (look, window.insert_hitbox(bounds, HitboxBehavior::Normal))
            },
            move |bounds, (look, hitbox), window, cx| {
                let started = Instant::now();
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint(&look, bounds, window, cx)
                });
                drawn.update(cx, |canvas, _| canvas.last_paint = started.elapsed());
                // On the window, because a drag may leave the surface.
                let moved = drawn.downgrade();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        let is_inside = hitbox.is_hovered(window);
                        _ = moved.update(cx, |canvas, cx| canvas.on_mouse_move(event, is_inside, cx));
                    }
                });
                let released = drawn.downgrade();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        _ = released.update(cx, |canvas, cx| canvas.on_mouse_up(cx));
                    }
                });
            },
        );
        let count = self.drawing.cards.len();
        div()
            .id("diagram")
            .role(Role::Figure)
            .aria_label(tr!("Diagram of %{count} tables", count))
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch))
            .on_key_down(cx.listener(Self::on_key))
            .child(surface.size_full())
    }
}

#[cfg(test)]
mod tests {
    // Not everything, because gpui has a `test` of its own.
    use super::{Camera, Place, ZOOMS, point, px};

    #[test]
    fn zooming_keeps_the_point_under_the_mouse() {
        let mut camera = Camera { at: Place { x: 10., y: -20. }, zoom: 0.5 };
        let mouse = point(px(300.), px(120.));
        let before = camera.to_drawing(mouse);
        camera.zoom_around(mouse, 1.7);
        let after = camera.to_drawing(mouse);
        assert!((before.x - after.x).abs() < 0.01 && (before.y - after.y).abs() < 0.01);
        camera.zoom_around(mouse, 100.);
        assert_eq!(camera.zoom, *ZOOMS.end());
    }
}
