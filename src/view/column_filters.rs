//! One line for each filter that is picked instead of typed: a column, an operator and a value.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    *,
};

use super::{
    date_chooser::{DateChooser, DateEvent, DateShape},
    grid_menu::under_cell,
};
use crate::filter::{Condition, Operator};

/// What a filter has to know of a column.
pub struct FilterColumn {
    pub name: String,
    /// Every value it can have. Empty when they are typed.
    pub choices: Vec<String>,
    pub dates: Option<DateShape>,
}

/// The person is done with a line, so the rows have to be read again.
pub struct FiltersChanged;

impl EventEmitter<FiltersChanged> for ColumnFilters {}

pub struct ColumnFilters {
    columns: Vec<FilterColumn>,
    lines: Vec<Line>,
    next_id: usize,
}

struct Line {
    /// The same while lines before it come and go.
    id: usize,
    column: String,
    operator: Operator,
    value: Entity<InputState>,
    /// Under the value while it is being chosen.
    dates: Option<(Entity<DateChooser>, Subscription)>,
    /// The next focus only comes back from the calendar.
    has_chosen: bool,
    _events: Subscription,
}

impl ColumnFilters {
    pub fn new() -> Self {
        Self { columns: Vec::new(), lines: Vec::new(), next_id: 0 }
    }

    pub fn set_columns(&mut self, columns: Vec<FilterColumn>, cx: &mut Context<Self>) {
        self.columns = columns;
        cx.notify();
    }

    /// Shows these instead of the ones that are there.
    pub fn replace(&mut self, conditions: Vec<Condition>, window: &mut Window, cx: &mut Context<Self>) {
        self.lines.clear();
        for condition in conditions {
            self.push(condition, window, cx);
        }
        cx.notify();
    }

    /// Without the lines that still miss their value.
    pub fn conditions(&self, cx: &App) -> Vec<Condition> {
        let conditions = self.lines.iter().map(|line| Condition {
            column: line.column.clone(),
            operator: line.operator,
            value: line.value.read(cx).value().to_string(),
        });
        conditions
            .filter(|condition| !condition.operator.takes_value() || !condition.value.is_empty())
            .collect()
    }

    pub fn add(&mut self, condition: Condition, window: &mut Window, cx: &mut Context<Self>) {
        self.push(condition, window, cx);
        cx.notify();
    }

    /// A line for the first column, with the cursor in its value.
    pub fn add_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(column) = self.columns.first().map(|column| column.name.clone()) else { return };
        self.add(Condition { column, ..Condition::default() }, window, cx);
        if let Some(line) = self.lines.last() {
            line.value.focus_handle(cx).focus(window, cx);
        }
    }

    fn push(&mut self, condition: Condition, window: &mut Window, cx: &mut Context<Self>) {
        let value =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Value")).default_value(condition.value));
        let id = self.next_id;
        let events = cx.subscribe_in(&value, window, move |view, value, event, window, cx| match event {
            InputEvent::PressEnter { .. } => {
                view.close_dates(id, cx);
                cx.emit(FiltersChanged);
            }
            InputEvent::Focus => {
                let has_chosen = view.line(id).is_some_and(|line| std::mem::take(&mut line.has_chosen));
                if !has_chosen {
                    view.open_dates(id, window, cx);
                }
            }
            InputEvent::Change => {
                let text = value.read(cx).value();
                if let Some(chooser) = view.chooser(id) {
                    chooser.update(cx, |chooser, cx| chooser.show(&text, window, cx));
                }
            }
            InputEvent::Blur => {
                if !view.chooser(id).is_some_and(|chooser| chooser.read(cx).is_focused(window, cx)) {
                    view.close_dates(id, cx);
                }
            }
        });
        self.lines.push(Line {
            id,
            column: condition.column,
            operator: condition.operator,
            value,
            dates: None,
            has_chosen: false,
            _events: events,
        });
        self.next_id += 1;
    }

    fn line(&mut self, id: usize) -> Option<&mut Line> {
        self.lines.iter_mut().find(|line| line.id == id)
    }

    fn chooser(&mut self, id: usize) -> Option<Entity<DateChooser>> {
        self.line(id)?.dates.as_ref().map(|(chooser, _)| chooser.clone())
    }

    fn close_dates(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(line) = self.line(id) {
            line.dates = None;
            cx.notify();
        }
    }

    fn open_dates(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.lines.iter_mut().find(|line| line.id == id) else { return };
        let column = self.columns.iter().find(|column| column.name == line.column);
        let Some(shape) = column.and_then(|column| column.dates) else { return };
        if line.dates.is_some() || !line.operator.compares() {
            return;
        }
        let value = line.value.read(cx).value();
        // A filter for NULL has an operator of its own.
        let chooser = cx.new(|cx| DateChooser::new(shape, Some(&value), false, window, cx));
        let events = cx.subscribe_in(&chooser, window, move |view, chooser, event, window, cx| {
            view.on_date_event(id, chooser, event, window, cx);
        });
        line.dates = Some((chooser, events));
        cx.notify();
    }

    fn on_date_event(
        &mut self,
        id: usize,
        chooser: &Entity<DateChooser>,
        event: &DateEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(value) = self.line(id).map(|line| line.value.clone()) else { return };
        if let (DateEvent::Changed, Some(chosen)) = (event, chooser.read(cx).value(cx))
            && value.read(cx).value() != chosen
        {
            value.update(cx, |value, cx| value.set_value(chosen, window, cx));
        }
        let is_done = match event {
            // The time may follow.
            DateEvent::Changed => !chooser.read(cx).has_time(),
            DateEvent::Done => true,
            DateEvent::Left if value.focus_handle(cx).is_focused(window) => return,
            DateEvent::Left | DateEvent::Cancelled | DateEvent::Null => {
                return self.close_dates(id, cx);
            }
        };
        if is_done {
            self.close_dates(id, cx);
            if let Some(line) = self.line(id) {
                line.has_chosen = true;
            }
            value.focus_handle(cx).focus(window, cx);
            cx.emit(FiltersChanged);
        }
    }

    /// Reads the rows again only when the line already filtered or does now.
    fn change(&mut self, id: usize, cx: &mut Context<Self>, change: impl FnOnce(&mut Line)) {
        let before = self.conditions(cx);
        if let Some(line) = self.lines.iter_mut().find(|line| line.id == id) {
            change(line);
        }
        self.tell_about_changes(before, cx);
    }

    fn remove(&mut self, id: usize, cx: &mut Context<Self>) {
        let before = self.conditions(cx);
        self.lines.retain(|line| line.id != id);
        self.tell_about_changes(before, cx);
    }

    fn tell_about_changes(&self, before: Vec<Condition>, cx: &mut Context<Self>) {
        if self.conditions(cx) != before {
            cx.emit(FiltersChanged);
        }
        cx.notify();
    }

    fn render_line(&self, line: &Line, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = line.id;
        let view = cx.weak_entity();
        let columns: Vec<String> = self.columns.iter().map(|column| column.name.clone()).collect();
        let column = Button::new(("filter-column", id))
            .outline()
            .xsmall()
            .label(line.column.clone())
            .dropdown_caret(true)
            .dropdown_menu({
                let view = view.clone();
                move |menu, _, _| {
                    let items = columns.iter().map(|column| {
                        let (view, column) = (view.clone(), column.clone());
                        PopupMenuItem::new(column.clone()).on_click(move |_, window, cx| {
                            let column = column.clone();
                            _ = view.update(cx, |view, cx| {
                                view.change(id, cx, |line| line.column = column);
                                // The cursor can be back in the value already, which then does not tell.
                                let value = view.line(id).map(|line| line.value.focus_handle(cx));
                                if value.is_some_and(|value| value.is_focused(window)) {
                                    view.open_dates(id, window, cx);
                                }
                            });
                        })
                    });
                    items.fold(menu.scrollable(true).max_h(px(320.)), |menu, item| menu.item(item))
                }
            });
        let operator = Button::new(("filter-operator", id))
            .outline()
            .xsmall()
            .label(tr!(line.operator.label()))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let items = Operator::ALL.map(|operator| {
                    let view = view.clone();
                    PopupMenuItem::new(tr!(operator.label())).on_click(move |_, _, cx| {
                        _ = view.update(cx, |view, cx| view.change(id, cx, |line| line.operator = operator));
                    })
                });
                items.into_iter().fold(menu, |menu, item| menu.item(item))
            });
        let known = self.columns.iter().find(|column| column.name == line.column);
        let choices = known.map(|column| column.choices.clone()).unwrap_or_default();
        let has_choices = !choices.is_empty() && line.operator.compares();
        let choice = has_choices.then(|| self.render_choice(line, choices, cx));
        let value = (line.operator.takes_value() && !has_choices).then(|| {
            let dates = line.dates.as_ref().map(|(chooser, _)| under_cell(chooser.clone()));
            let input = Input::new(&line.value)
                .id(("filter-value", id))
                .aria_label(tr!("Value for %{column}", column = line.column))
                .xsmall()
                .w(px(220.))
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone());
            // Also when the cursor is there already.
            let open = cx.listener(move |view, _: &MouseDownEvent, window, cx| {
                view.open_dates(id, window, cx);
            });
            let input = div().capture_any_mouse_down(open).child(input);
            div().relative().child(input).children(dates)
        });
        let remove = Button::new(("filter-remove", id))
            .ghost()
            .xsmall()
            .icon(IconName::X)
            .tooltip(tr!("Remove this filter"))
            .on_click(cx.listener(move |view, _, _, cx| view.remove(id, cx)));
        h_flex().gap_1p5().child(column).child(operator).children(choice).children(value).child(remove)
    }

    fn render_choice(
        &self,
        line: &Line,
        choices: Vec<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = line.id;
        let current = line.value.read(cx).value();
        let label = if current.is_empty() { tr!("Choose").into() } else { current.clone() };
        let view = cx.weak_entity();
        Button::new(("filter-choice", id)).outline().xsmall().label(label).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let items = choices.iter().map(|choice| {
                    let (view, chosen) = (view.clone(), choice.clone());
                    let item = PopupMenuItem::new(choice.clone()).checked(*choice == current);
                    item.on_click(move |_, window, cx| {
                        _ = view.update(cx, |view, cx| {
                            let before = view.conditions(cx);
                            if let Some(line) = view.line(id) {
                                let value = line.value.clone();
                                value.update(cx, |value, cx| value.set_value(chosen.clone(), window, cx));
                            }
                            view.tell_about_changes(before, cx);
                        });
                    })
                });
                items.fold(menu.scrollable(true).max_h(px(320.)), |menu, item| menu.item(item))
            },
        )
    }
}

impl Render for ColumnFilters {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.lines.is_empty() {
            return div();
        }
        let lines: Vec<_> =
            self.lines.iter().map(|line| self.render_line(line, cx).into_any_element()).collect();
        v_flex()
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(lines)
    }
}
