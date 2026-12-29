//! A calendar with the time beside it, for every place that takes a date: a cell, the form of a row and a filter.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        calendar::{Calendar, CalendarEvent, CalendarState, Date},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::db::Engine;

const KEY_CONTEXT: &str = "SwaleDate";
/// Of a date such as 2026-12-25, which every engine writes this way.
const DATE_LENGTH: usize = 10;

actions!(swale, [CancelDate]);

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CancelDate, Some(KEY_CONTEXT))]);
}

/// How the values of a type are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateShape {
    /// The first moment of a day, without the date. None for a type that has no time.
    start_of_day: Option<&'static str>,
    separator: char,
}

impl DateShape {
    /// None for a type that holds no date.
    pub fn of(engine: Engine, data_type: &str) -> Option<Self> {
        let data_type = data_type.to_lowercase();
        let name = data_type.split(['(', ' ']).next().unwrap_or_default();
        match name {
            "date" if engine == Engine::MongoDb => {
                Some(Self { start_of_day: Some("00:00:00Z"), separator: 'T' })
            }
            "date" | "date32" => Some(Self { start_of_day: None, separator: ' ' }),
            "datetime" | "datetime2" | "datetime64" | "datetimeoffset" | "smalldatetime" | "timestamp"
            | "timestamptz" => Some(Self { start_of_day: Some("00:00:00"), separator: ' ' }),
            _ => None,
        }
    }

    pub fn has_time(self) -> bool {
        self.start_of_day.is_some()
    }
}

/// The date and what follows it. None for a value that a calendar cannot show, such as `infinity` or a year before
/// our era.
fn split(text: &str) -> Option<(&str, &str)> {
    let (date, rest) = (text.get(..DATE_LENGTH)?, text.get(DATE_LENGTH..)?);
    let is_time = |rest: &str| rest.starts_with(|first: char| first.is_ascii_digit());
    if rest.ends_with("BC") {
        return None;
    }
    let is_known = rest.is_empty() || rest.strip_prefix([' ', 'T']).is_some_and(is_time);
    let is_date = date.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    (is_known && is_date).then_some((date, rest))
}

pub enum DateEvent {
    /// The person picked a day or typed a time.
    Changed,
    /// The person wants to keep the value.
    Done,
    Null,
    /// The keys go somewhere else now.
    Left,
    Cancelled,
}

pub struct DateChooser {
    shape: DateShape,
    calendar: Entity<CalendarState>,
    time: Entity<InputState>,
    /// What stood behind the date in a column that has no time.
    rest: String,
    /// As it was opened, to tell whether anything was chosen.
    initial: Option<String>,
    accepts_null: bool,
    focus: FocusHandle,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<DateEvent> for DateChooser {}

impl Focusable for DateChooser {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DateChooser {
    pub fn new(
        shape: DateShape,
        value: Option<&str>,
        accepts_null: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let calendar = cx.new(|cx| CalendarState::new(window, cx));
        let start_of_day = shape.start_of_day.unwrap_or_default();
        let time =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Time")).default_value(start_of_day));
        let focus = cx.focus_handle();
        let subscriptions = [
            cx.subscribe(&calendar, |_, _, event, cx| {
                let CalendarEvent::Selected(_) = event;
                cx.emit(DateEvent::Changed);
            }),
            cx.subscribe(&time, |_, _, event, cx| match event {
                InputEvent::Change => cx.emit(DateEvent::Changed),
                InputEvent::PressEnter { .. } => cx.emit(DateEvent::Done),
                _ => {}
            }),
            cx.on_focus_out(&focus, window, |_, _, _, cx| cx.emit(DateEvent::Left)),
        ];
        let mut chooser = Self {
            shape,
            calendar,
            time,
            rest: String::new(),
            initial: None,
            accepts_null,
            focus,
            _subscriptions: subscriptions,
        };
        chooser.show(value.unwrap_or_default(), window, cx);
        chooser.initial = chooser.value(cx);
        chooser
    }

    pub fn has_time(&self) -> bool {
        self.shape.has_time()
    }

    /// Follows what is typed next to it. A text that is no date yet changes nothing.
    pub fn show(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((date, rest)) = split(text) else { return };
        let Ok(date) = date.parse() else { return };
        self.calendar.update(cx, |calendar, cx| calendar.set_date(Date::Single(Some(date)), window, cx));
        let separator = rest.chars().next();
        self.shape.separator = separator.unwrap_or(self.shape.separator);
        if !self.has_time() {
            self.rest = rest.to_owned();
            return;
        }
        let time = separator.map_or("", |separator| &rest[separator.len_utf8()..]);
        if self.time.read(cx).value() != time {
            self.time.update(cx, |input, cx| input.set_value(time.to_owned(), window, cx));
        }
    }

    /// None before a day is picked.
    pub fn value(&self, cx: &App) -> Option<String> {
        let Date::Single(Some(date)) = self.calendar.read(cx).date() else { return None };
        if !self.has_time() {
            return Some(format!("{date}{}", self.rest));
        }
        let time = self.time.read(cx).value();
        match time.trim() {
            "" => Some(date.to_string()),
            time => Some(format!("{date}{}{time}", self.shape.separator)),
        }
    }

    /// None when the person did not choose anything else.
    pub fn new_value(&self, cx: &App) -> Option<String> {
        self.value(cx).filter(|value| self.initial.as_ref() != Some(value))
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }
}

impl Render for DateChooser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let time = self.has_time().then(|| {
            Input::new(&self.time)
                .id("date-time")
                .aria_label(tr!("Time"))
                .small()
                .w(px(150.))
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
        });
        let null = self.accepts_null.then(|| {
            Button::new("date-null")
                .ghost()
                .small()
                .label("NULL")
                .text_color(cx.theme().muted_foreground)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DateEvent::Null)))
        });
        let has_side = time.is_some() || null.is_some();
        h_flex()
            .id("date-chooser")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &CancelDate, _, cx| cx.emit(DateEvent::Cancelled)))
            // The rows below would take the click.
            .occlude()
            .items_start()
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .child(Calendar::new(&self.calendar).small().border_0())
            .when(has_side, |this| {
                this.child(v_flex().p_3().pl_0().gap_2().items_start().children(time).children(null))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{DateShape, Engine, split};

    #[test]
    fn knows_which_types_hold_a_date() {
        let has_time = |engine, data_type| DateShape::of(engine, data_type).map(DateShape::has_time);
        assert_eq!(has_time(Engine::Postgres, "date"), Some(false));
        for data_type in ["timestamp without time zone", "timestamp(3) with time zone"] {
            assert_eq!(has_time(Engine::Postgres, data_type), Some(true), "{data_type}");
        }
        for data_type in ["datetime", "datetime(6)", "timestamp"] {
            assert_eq!(has_time(Engine::MySql, data_type), Some(true), "{data_type}");
        }
        for data_type in ["daterange", "time without time zone", "interval", "text", ""] {
            assert_eq!(has_time(Engine::Postgres, data_type), None, "{data_type}");
        }
    }

    #[test]
    fn keeps_what_a_calendar_cannot_show() {
        assert_eq!(split("2026-12-25 10:20:30.5+03"), Some(("2026-12-25", " 10:20:30.5+03")));
        assert_eq!(split("2026-12-25T10:20:30Z"), Some(("2026-12-25", "T10:20:30Z")));
        for other in [
            "infinity",
            "0044-03-15 BC",
            "0044-03-15 10:00:00 BC",
            "12026-01-01",
            "2026-12-2",
            "",
            "ğğğğğğğğğğ",
        ] {
            assert_eq!(split(other), None, "{other}");
        }
    }
}
