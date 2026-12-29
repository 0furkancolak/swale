//! One open table: its filter, its rows, the selected value and the changes that are not saved yet.

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        label::Label,
        menu::DropdownMenu as _,
        spinner::Spinner,
        table::{TableEvent, TableState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    browser::ConnectionLost,
    changes::History,
    column_filters::{ColumnFilters, FilterColumn, FiltersChanged},
    date_chooser::DateShape,
    editing,
    export_button::{ExportButton, ExportRows},
    filter_field::{FilterField, FilterSubmitted},
    find_rows::FindRows,
    format::{format_changes, format_row_count, group_thousands},
    grid::{
        FilterBy, Grid, OpenReference, WriteStatement, command, data_table, new_grid_state, replace_grid,
    },
    grid_menu::{fill_columns_menu, grid_scope},
    key_tree::ShowPrefix,
    keys::{ReloadPage, UndoChange},
    parts::{bar, error_text, message, retry_button},
    row_form::render_row_form,
    shape::Shape,
};
use crate::{
    db::{
        Column, Engine, Page, Position, Relation, Selection, Server, Sort, Table,
        details::{partition_key, references::list_references},
        edit::Access,
    },
    filter::{
        Filters, can_filter_by_column,
        case::{self, OtherCase, look_for_other_case, with_right_case},
        suggest::{KnownColumn, values_in_type},
    },
    runtime, theme,
    workbench::session::{SavedSort, TableLook},
};

const KEY_CONTEXT: &str = "SwaleTable";
/// Keeps the last rows above the bar that floats there.
const CHANGES_HEIGHT: Pixels = px(68.);

actions!(swale, [SaveChanges, FilterRows, FindInRows, ShowRowForm, AddRow, DeleteRows, UndoEdit, RedoEdit]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(command!("s"), SaveChanges, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("shift-s"), ExportRows, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("f"), FilterRows, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("shift-f"), FindInRows, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("shift-i"), ShowRowForm, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("n"), AddRow, Some(KEY_CONTEXT)),
        // The key that a Mac calls Delete is backspace.
        KeyBinding::new(command!("backspace"), DeleteRows, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("delete"), DeleteRows, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("z"), UndoEdit, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("shift-z"), RedoEdit, Some(KEY_CONTEXT)),
    ]);
}

enum State {
    Opening { _task: Task<()> },
    Open,
    Failed(String),
}

/// One look for other spellings, when a filter found no rows.
struct OtherCaseSearch {
    filters: Filters,
    found: Option<OtherCase>,
    _task: Task<()>,
}

pub struct TableView {
    server: Arc<Server>,
    relation: Relation,
    state: State,
    filter: Entity<FilterField>,
    column_filters: Entity<ColumnFilters>,
    grid: Entity<TableState<Grid>>,
    export: Entity<ExportButton>,
    find: Entity<FindRows>,
    other_case: Option<OtherCaseSearch>,
    /// How it was left. Only whether it shows the form is kept up to date, `look` knows the rest.
    first_look: TableLook,
    /// None in the first moment, and for engines whose rows are best seen as a table.
    shape: Option<Shape>,
    /// First in the bar, for what belongs to the place the table is shown in.
    header_slot: Option<AnyView>,
    _references: Option<Task<()>>,
    _partition_key: Option<Task<()>>,
    _subscriptions: [Subscription; 7],
}

impl EventEmitter<ConnectionLost> for TableView {}
/// Whoever shows the tables opens the other one, with this filter.
impl EventEmitter<OpenReference> for TableView {}
impl EventEmitter<WriteStatement> for TableView {}

impl TableView {
    pub fn new(
        server: Arc<Server>,
        relation: Relation,
        look: TableLook,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| FilterField::new(server.engine(), look.filter.clone(), window, cx));
        let column_filters = cx.new(|cx| {
            let mut filters = ColumnFilters::new();
            filters.replace(look.conditions.clone(), window, cx);
            filters
        });
        let grid = cx.new(|cx| new_grid_state(window, cx));
        let export = cx.new(|_| ExportButton::new(grid.clone(), relation.name.clone()));
        let find = cx.new(|_| FindRows::new(grid.clone()));
        let subscriptions = [
            cx.subscribe_in(&filter, window, |view, _, _: &FilterSubmitted, window, cx| {
                view.read_filtered_rows(window, cx);
            }),
            cx.subscribe_in(&column_filters, window, |view, _, _: &FiltersChanged, window, cx| {
                view.read_filtered_rows(window, cx);
            }),
            cx.subscribe_in(&grid, window, |view, _, FilterBy(condition), window, cx| {
                view.column_filters.update(cx, |filters, cx| filters.add(condition.clone(), window, cx));
                view.read_filtered_rows(window, cx);
            }),
            cx.observe(&grid, |view, _, cx| {
                view.look_for_other_case(cx);
                cx.notify();
            }),
            cx.subscribe(&grid, |_, _, reference: &OpenReference, cx| cx.emit(reference.clone())),
            cx.subscribe(&grid, |_, _, statement: &WriteStatement, cx| cx.emit(statement.clone())),
            cx.subscribe_in(&grid, window, |_, grid, event, window, cx| match event {
                TableEvent::DoubleClickedCell(row, place) => {
                    grid.update(cx, |table, cx| {
                        if let Some(column) = table.delegate().shown_columns().get(*place).copied() {
                            editing::start(table, *row, column, window, cx);
                        }
                    });
                }
                // What was said about another cell is read by now.
                TableEvent::SelectCell(..) => {
                    grid.update(cx, |table, _| table.delegate_mut().editing.notice = None);
                }
                _ => {}
            }),
        ];
        let state = Self::start_opening(&server, &relation, &look, cx);
        Self {
            server,
            relation,
            state,
            filter,
            column_filters,
            grid,
            export,
            find,
            shape: None,
            other_case: None,
            header_slot: None,
            _references: None,
            _partition_key: None,
            first_look: look,
            _subscriptions: subscriptions,
        }
    }

    /// How it looks now, for the next time it is opened.
    pub fn look(&self, cx: &App) -> TableLook {
        if !matches!(self.state, State::Open) {
            return self.first_look.clone();
        }
        let grid = self.grid.read(cx).delegate();
        let selection = grid.selection();
        let sort = selection.sort.clone();
        TableLook {
            filter: grid.filters.typed.clone(),
            conditions: grid.filters.conditions.clone(),
            sort: sort.map(|Sort { column, descending }| SavedSort { column, descending }),
            column_widths: grid.chosen_widths.clone(),
            columns: grid.layout().clone(),
            ..self.first_look.clone()
        }
    }

    /// Whether leaving this table now would lose something, also while it is saving.
    pub fn has_changes(&self, cx: &App) -> bool {
        self.grid.read(cx).delegate().editing.has_changes(cx)
    }

    #[allow(dead_code, reason = "for the page around it")]
    pub fn set_header_slot(&mut self, slot: AnyView, cx: &mut Context<Self>) {
        self.header_slot = Some(slot);
        cx.notify();
    }

    /// Goes on at once without changes, and otherwise only when the person agrees to lose them.
    pub fn leave(&self, window: &mut Window, cx: &mut App, go_on: impl Fn(&mut Window, &mut App) + 'static) {
        editing::leave(&self.grid, window, cx, go_on);
    }

    /// What a search through the rows has to know. None until the table is open.
    pub fn engine_and_columns(&self, cx: &App) -> Option<(Engine, Vec<Column>)> {
        let is_open = matches!(self.state, State::Open);
        is_open.then(|| (self.server.engine(), self.grid.read(cx).delegate().columns.clone()))
    }

    /// Replaces every filter. Shows this one in its field too, so it can be read, changed and cleared.
    pub fn apply_filter(&mut self, filter: String, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_filters(Filters { typed: filter, conditions: Vec::new() }, window, cx);
    }

    fn apply_filters(&mut self, filters: Filters, window: &mut Window, cx: &mut Context<Self>) {
        let (field, column_filters) = (self.filter.clone(), self.column_filters.clone());
        let grid = self.grid.clone();
        self.leave(window, cx, move |window, cx| {
            let Filters { typed, conditions } = filters.clone();
            field.update(cx, |field, cx| field.set_text(typed, window, cx));
            column_filters.update(cx, |picked, cx| picked.replace(conditions, window, cx));
            grid.update(cx, |table, cx| table.delegate_mut().set_filters(filters.clone(), cx));
        });
    }

    /// Looks once for each filter that found nothing.
    fn look_for_other_case(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        let is_empty = grid.row_count() == 0 && !grid.is_loading() && grid.error.is_none();
        let filters = grid.filters.clone();
        let is_open = matches!(self.state, State::Open);
        if !is_open || !is_empty || filters == Filters::default() {
            self.other_case = None;
            return;
        }
        if self.other_case.as_ref().is_some_and(|search| search.filters == filters) {
            return;
        }
        let (server, relation, columns) = (self.server.clone(), self.relation.clone(), grid.columns.clone());
        let looked = runtime::spawn(cx, {
            let filters = filters.clone();
            async move { look_for_other_case(&server, &relation, &columns, &filters).await }
        });
        let task = cx.spawn(async move |view, cx| {
            // It was only meant to help, so its error is none for the person.
            let Ok(found) = looked.await else { return };
            _ = view.update(cx, |view, cx| {
                if let Some(search) = &mut view.other_case {
                    search.found = found;
                    cx.notify();
                }
            });
        });
        self.other_case = Some(OtherCaseSearch { filters, found: None, _task: task });
    }

    /// None until the first rows are here. For tests.
    pub fn loaded_rows(&self, cx: &App) -> Option<usize> {
        matches!(self.state, State::Open).then(|| self.grid.read(cx).delegate().row_count())
    }

    fn start_opening(
        server: &Arc<Server>,
        relation: &Relation,
        look: &TableLook,
        cx: &mut Context<Self>,
    ) -> State {
        let opened = runtime::spawn(cx, read_first_page(server.clone(), relation.clone(), look.clone()));
        let task = cx.spawn(async move |view, cx| {
            let opened = opened.await;
            _ = view.update(cx, |view, cx| view.finish_opening(opened, cx));
        });
        State::Opening { _task: task }
    }

    fn finish_opening(&mut self, opened: anyhow::Result<FirstPage>, cx: &mut Context<Self>) {
        self.state = match opened {
            Ok(FirstPage { table, access, selection, filters, page }) => {
                let known = known_columns(self.server.engine(), &table, &access);
                self.filter.update(cx, |filter, cx| filter.set_columns(known, cx));
                let columns = filter_columns(self.server.engine(), &table, &access);
                self.column_filters.update(cx, |picked, cx| picked.set_columns(columns, cx));
                let mut grid = Grid::of_table(self.server.clone(), table, access, page, cx);
                let look = &self.first_look;
                grid.restore(selection, filters, look.column_widths.clone(), look.columns.clone());
                replace_grid(&self.grid, grid, cx);
                // It drew the rows from before.
                self.shape = None;
                self.read_references(cx);
                self.read_partition_key(cx);
                let filters = self.shown_filters(cx);
                // Typed meanwhile, or it failed. Then its error shows above rows that can be used.
                if filters != self.grid.read(cx).delegate().filters {
                    self.grid.update(cx, |table, cx| table.delegate_mut().set_filters(filters, cx));
                }
                State::Open
            }
            Err(error) => State::Failed(format!("{error:#}")),
        };
        cx.notify();
    }

    fn read_references(&mut self, cx: &mut Context<Self>) {
        let (server, relation) = (self.server.clone(), self.relation.clone());
        let references = runtime::spawn(cx, async move { list_references(&server, &relation).await });
        let grid = self.grid.clone();
        self._references = Some(cx.spawn(async move |_, cx| {
            // Without them the table only lacks its links, which is no reason to show an error.
            if let Ok(references) = references.await {
                grid.update(cx, |table, cx| {
                    table.delegate_mut().references = references;
                    cx.notify();
                });
            }
        }));
    }

    fn read_partition_key(&mut self, cx: &mut Context<Self>) {
        let (server, relation) = (self.server.clone(), self.relation.clone());
        let names = runtime::spawn(cx, async move { partition_key(&server, &relation).await });
        let grid = self.grid.clone();
        self._partition_key = Some(cx.spawn(async move |_, cx| {
            // Without it the rows only lack their groups, which is no reason to show an error.
            if let Ok(names) = names.await {
                grid.update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    let places = names
                        .iter()
                        .filter_map(|name| grid.columns.iter().position(|column| column.name == *name));
                    grid.partition_key = places.collect();
                    cx.notify();
                });
            }
        }));
    }

    /// Made when it is first drawn, because only then there is a window for it.
    fn make_shape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shape.is_some() || self.first_look.shows_as_table || !matches!(self.state, State::Open) {
            return;
        }
        self.shape = Shape::of(&self.grid, window, cx);
        // The keys were for the table, or for a view that is gone.
        let grid = self.grid.focus_handle(cx);
        if let Some(shape) = &self.shape
            && window.focused(cx).is_none_or(|focused| focused == grid)
        {
            shape.focus(window, cx);
        }
        if let Some(Shape::Keys(keys)) = &self.shape {
            cx.subscribe_in(keys, window, |view, _, ShowPrefix(pattern), window, cx| {
                view.apply_filter(pattern.clone(), window, cx);
            })
            .detach();
        }
    }

    fn toggle_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.first_look.shows_as_table = !self.first_look.shows_as_table;
        self.shape = None;
        self.grid.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn open_again(&mut self, cx: &mut Context<Self>) {
        if self.server.is_closed() {
            cx.emit(ConnectionLost);
        } else {
            self.state = Self::start_opening(&self.server, &self.relation, &self.first_look, cx);
            cx.notify();
        }
    }

    /// As the fields show them, which the rows may not follow yet.
    fn shown_filters(&self, cx: &App) -> Filters {
        Filters {
            typed: self.filter.read(cx).text(cx),
            conditions: self.column_filters.read(cx).conditions(cx),
        }
    }

    fn read_filtered_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Open) {
            return;
        }
        let (filters, grid) = (self.shown_filters(cx), self.grid.clone());
        self.leave(window, cx, move |_, cx| {
            grid.update(cx, |table, cx| table.delegate_mut().set_filters(filters.clone(), cx));
        });
    }

    /// Reads the rows again from the first page.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grid = self.grid.clone();
        self.leave(window, cx, move |_, cx| {
            grid.update(cx, |table, cx| table.delegate_mut().reload(cx));
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.shape {
            Some(shape) => shape.focus(window, cx),
            None => self.grid.focus_handle(cx).focus(window, cx),
        }
    }

    fn load_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.server.is_closed() {
            // Connecting again opens the table anew.
            let view = cx.weak_entity();
            self.leave(window, cx, move |_, cx| {
                let view = view.clone();
                // Without changes this runs at once, while the view is still busy.
                cx.defer(move |cx| _ = view.update(cx, |_, cx| cx.emit(ConnectionLost)));
            });
        } else {
            self.grid.update(cx, |table, cx| table.delegate_mut().load_next_page(cx));
        }
    }

    fn render_open(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let filter_start = if can_filter_by_column(self.server.engine()) {
            self.render_add_filter(cx).into_any_element()
        } else {
            let muted = cx.theme().muted_foreground;
            Icon::new(IconName::ListFilter).small().text_color(muted).into_any_element()
        };
        let right_case = self.render_right_case(cx);
        let table = self.grid.read(cx);
        let grid = table.delegate();
        let reload = Button::new("reload-table")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .tooltip_with_action(tr!("Reload"), &ReloadPage, None)
            .loading(grid.is_loading())
            .on_click(cx.listener(|view, _, window, cx| view.reload(window, cx)));
        let status = Label::new(grid.status())
            .id("row-status")
            .flex_shrink_0()
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        let filter = h_flex().child(filter_start).child(self.filter.clone());
        let failure = grid.error.clone().map(|error| {
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(div().flex_1().min_w_0().child(error_text("grid-error", error, cx)))
                .children(right_case)
                .child(retry_button(
                    cx.listener(|view, _: &ClickEvent, window, cx| view.load_again(window, cx)),
                ))
        });
        let has_changes = grid.editing.has_changes(cx);
        let is_table = self.shape.is_none();
        let content = v_flex()
            .size_full()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|view, _: &SaveChanges, window, cx| view.save(window, cx)))
            .on_action(cx.listener(|view, _: &FilterRows, window, cx| {
                view.filter.update(cx, |filter, cx| filter.focus(window, cx));
            }))
            .on_action(cx.listener(|view, _: &FindInRows, window, cx| {
                view.find.update(cx, |find, cx| find.open(window, cx));
            }))
            .on_action(cx.listener(|view, _: &ShowRowForm, _, cx| view.show_row_form(cx)))
            .on_action(cx.listener(|view, _: &AddRow, window, cx| view.add_row(window, cx)))
            .on_action(cx.listener(|view, _: &DeleteRows, _, cx| view.delete_rows(cx)))
            .on_action(cx.listener(|view, _: &UndoEdit, _, cx| view.step(History::undo, cx)))
            .on_action(cx.listener(|view, _: &RedoEdit, _, cx| view.step(History::redo, cx)))
            .on_action(cx.listener(|view, _: &ExportRows, _, cx| {
                view.export.update(cx, |export, cx| export.choose_file_and_format(cx));
            }))
            .child(
                bar(cx)
                    .children(self.header_slot.clone())
                    .child(div().flex_1().min_w_0().child(filter))
                    .child(status)
                    .child(reload)
                    .child(self.export.clone())
                    .children(self.render_add_row(cx))
                    .children(self.render_table_button(cx))
                    .children(is_table.then(|| self.render_columns_button()))
                    .children(is_table.then(|| self.render_row_form_button(cx))),
            )
            .child(self.column_filters.clone())
            .children(self.render_other_case(cx))
            .child(self.find.clone());
        let rows = v_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .bg(theme::well())
            .when(has_changes, |this| this.pb(CHANGES_HEIGHT))
            .child(match &self.shape {
                Some(shape) => div().flex_1().min_h_0().child(shape.view()).into_any_element(),
                None => {
                    let table = data_table(&self.grid, cx);
                    grid_scope(&self.grid, cx).flex_1().min_h_0().child(table).into_any_element()
                }
            })
            .children(self.render_changes(cx));
        let row_form = (is_table && self.first_look.shows_row_form).then(|| render_row_form(&self.grid, cx));
        content
            .child(h_flex().flex_1().min_h_0().items_stretch().child(rows).children(row_form))
            .children(failure)
    }

    /// For an error that comes from a name in the wrong case.
    fn render_right_case(&self, cx: &mut Context<Self>) -> Option<Button> {
        let grid = self.grid.read(cx).delegate();
        let right = with_right_case(&grid.filters.typed, self.server.engine(), &grid.columns)?;
        let filters = Filters { typed: right.typed, ..grid.filters.clone() };
        let button =
            Button::new("use-right-case").outline().small().label(tr!("Use %{right}", right = right.name));
        Some(button.on_click(cx.listener(move |view, _, window, cx| {
            view.apply_filters(filters.clone(), window, cx);
        })))
    }

    /// Below a filter without rows: what it would find in another spelling.
    fn render_other_case(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (text, use_first, ignore_case) = match self.other_case.as_ref()?.found.as_ref()? {
            OtherCase::TooLarge { value } => {
                let rows = format_row_count(case::MAX_SEARCHED_ROWS, false, None);
                let text = tr!(
                    "No rows with '%{value}'. Other spellings were looked for in %{rows} only.",
                    value,
                    rows
                );
                (text, None, None)
            }
            OtherCase::Found { value, spellings, any_case } => {
                let known = spellings.iter().map(|found| {
                    tr!("%{rows} with '%{value}'", rows = group_thousands(found.rows), value = found.value)
                });
                let known = known.collect::<Vec<_>>().join(", ");
                let use_first = spellings.first().and_then(|first| {
                    let label = tr!("Use '%{value}'", value = first.value);
                    Some(self.filters_button("use-spelling", label, first.filters.clone()?, cx))
                });
                let ignore = self.filters_button("ignore-case", tr!("Ignore case"), any_case.clone(), cx);
                (tr!("No rows with '%{value}'. %{known}.", value, known), use_first, Some(ignore))
            }
        };
        let line = bar(cx)
            .child(Label::new(text).id("other-case").flex_1().min_w_0().truncate())
            .children(use_first)
            .children(ignore_case);
        Some(line)
    }

    fn filters_button(
        &self,
        id: &'static str,
        label: String,
        filters: Filters,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id).outline().small().label(label).on_click(cx.listener(move |view, _, window, cx| {
            view.apply_filters(filters.clone(), window, cx);
        }))
    }

    fn show_row_form(&mut self, cx: &mut Context<Self>) {
        self.first_look.shows_row_form = !self.first_look.shows_row_form;
        cx.notify();
    }

    /// Only where the rows are usually shown in another way.
    fn render_table_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        if self.shape.is_none() && !self.first_look.shows_as_table {
            return None;
        }
        let button = Button::new("show-as-table")
            .ghost()
            .small()
            .icon(IconName::Table2)
            .label(tr!("Table"))
            .selected(self.first_look.shows_as_table)
            .tooltip(tr!("Show rows under columns"))
            .on_click(cx.listener(|view, _, window, cx| view.toggle_table(window, cx)));
        Some(button)
    }

    fn render_columns_button(&self) -> impl IntoElement + use<> {
        let grid = self.grid.clone();
        Button::new("columns")
            .ghost()
            .small()
            .icon(IconName::Columns3)
            .tooltip(tr!("Show or hide columns"))
            .dropdown_menu(move |menu, _, cx| fill_columns_menu(menu, &grid, cx))
    }

    fn render_row_form_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("show-row-form")
            .ghost()
            .small()
            .icon(IconName::PanelRight)
            .selected(self.first_look.shows_row_form)
            .tooltip_with_action(tr!("Show the selected row as a form"), &ShowRowForm, Some(KEY_CONTEXT))
            .on_click(cx.listener(|view, _, _, cx| view.show_row_form(cx)))
    }

    fn render_add_filter(&self, cx: &mut Context<Self>) -> Button {
        Button::new("add-filter")
            .ghost()
            .xsmall()
            .icon(IconName::ListFilter)
            .tooltip(tr!("Filter by a column"))
            .on_click(cx.listener(|view, _, window, cx| {
                view.column_filters.update(cx, |filters, cx| filters.add_empty(window, cx));
            }))
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        editing::review_and_save(&self.grid, window, cx);
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |table, cx| editing::add_row(table, window, cx));
    }

    /// Only marks them.
    fn delete_rows(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |table, cx| {
            let rows = editing::selected_rows(table, cx);
            if !rows.is_empty() {
                editing::delete_rows(table, &rows, cx);
            }
        });
    }

    fn step(&mut self, step: fn(&mut History) -> bool, cx: &mut Context<Self>) {
        self.grid.update(cx, |table, cx| editing::step(table, step, cx));
    }

    /// Adds a row, or says why nothing can be changed. None when only the rows that are there can be changed.
    fn render_add_row(&self, cx: &mut Context<Self>) -> Option<Button> {
        let editing = &self.grid.read(cx).delegate().editing;
        if let Some(reason) = editing.read_only_reason() {
            let read_only = Button::new("read-only")
                .ghost()
                .small()
                .icon(IconName::Lock)
                .label(tr!("Read only"))
                .tooltip(reason.to_owned())
                .text_color(cx.theme().muted_foreground)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.grid.update(cx, |table, cx| {
                        let editing = &mut table.delegate_mut().editing;
                        editing.notice = editing.read_only_reason().map(|reason| reason.to_owned().into());
                        cx.notify();
                    });
                }));
            return Some(read_only);
        }
        if !editing.can_add_rows() {
            return None;
        }
        let add = Button::new("add-row")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip_with_action(tr!("Add a row"), &AddRow, Some(KEY_CONTEXT))
            .on_click(cx.listener(|view, _, window, cx| view.add_row(window, cx)));
        Some(add)
    }

    /// Floats over the end of the rows. None when there is nothing to save and nothing to say.
    fn render_changes(&self, cx: &mut Context<Self>) -> Option<Div> {
        let editing = &self.grid.read(cx).delegate().editing;
        let has_changes = editing.has_changes(cx);
        if !has_changes && editing.notice.is_none() && editing.error.is_none() {
            return None;
        }
        let error = editing.error.clone().map(|error| {
            let error = error_text("save-error", error, cx);
            div().id("save-error-text").px_2().py_1().max_h(px(160.)).overflow_y_scroll().child(error)
        });
        let notice = editing.notice.clone().map(|notice| {
            let notice = Label::new(notice).id("notice").text_color(cx.theme().muted_foreground);
            // Only the notice about saving has something to undo.
            let undo = editing.undo_id.clone().filter(|_| editing.has_saved && !has_changes).map(|id| {
                Button::new("undo-saved").ghost().small().label(tr!("Undo")).on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(UndoChange(id.clone())), cx);
                })
            });
            h_flex().gap_2().px_2().py_1().child(notice).children(undo)
        });
        let actions = has_changes.then(|| self.render_change_actions(cx));
        let theme = cx.theme();
        let card = v_flex()
            .occlude()
            .max_w(px(560.))
            .p_1p5()
            .gap_1()
            .text_sm()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.input)
            .shadow_lg()
            .children(error)
            .children(notice)
            .children(actions);
        Some(div().absolute().left_0().right_0().bottom_3().px_3().flex().justify_center().child(card))
    }

    fn render_change_actions(&self, cx: &mut Context<Self>) -> Div {
        let editing = &self.grid.read(cx).delegate().editing;
        let count = match editing.changes.count() {
            // A cell that is being typed in counts once it is left.
            0 => tr!("Not saved"),
            count => tr!("%{count}, not saved", count = format_changes(count)),
        };
        let is_saving = editing.is_saving();
        let discard = Button::new("discard-changes")
            .ghost()
            .small()
            .label(tr!("Discard"))
            .disabled(is_saving)
            .on_click(cx.listener(|view, _, _, cx| {
                view.grid.update(cx, |table, cx| editing::discard(table, cx));
            }));
        let review = Button::new("save-changes")
            .primary()
            .small()
            .label(tr!("Save"))
            .loading(is_saving)
            .tooltip_with_action(tr!("Shows what will run, then saves"), &SaveChanges, Some(KEY_CONTEXT))
            .on_click(cx.listener(|view, _, window, cx| view.save(window, cx)));
        h_flex()
            .gap_2()
            .child(div().flex_1().px_2().child(Label::new(count).id("change-count")))
            .child(discard)
            .child(review)
    }
}

/// What the suggestions of the filter know about the columns.
fn known_columns(engine: Engine, table: &Table, access: &Access) -> Vec<KnownColumn> {
    let columns = table.columns.iter().enumerate().map(|(index, column)| {
        let (accepts_null, values) = match access {
            Access::Editable(rules) => {
                (rules.columns[index].accepts_null, rules.columns[index].choices.clone())
            }
            // Without rules nothing says that NULL is not there.
            Access::ReadOnly(_) => (true, values_in_type(&column.data_type, engine)),
        };
        KnownColumn {
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            is_numeric: column.is_numeric,
            accepts_null,
            values,
        }
    });
    columns.collect()
}

fn filter_columns(engine: Engine, table: &Table, access: &Access) -> Vec<FilterColumn> {
    let columns = table.columns.iter().enumerate().map(|(index, column)| {
        let choices = match access {
            Access::Editable(rules) => rules.columns[index].choices.clone(),
            // shortcut: rows that cannot be changed have no rules, so their choices are typed. Read them apart from
            // the rules when people filter views by them.
            Access::ReadOnly(_) => Vec::new(),
        };
        let dates = DateShape::of(engine, &column.data_type);
        FilterColumn { name: column.name.clone(), choices, dates }
    });
    columns.collect()
}

struct FirstPage {
    table: Table,
    access: Access,
    selection: Selection,
    filters: Filters,
    page: Page,
}

async fn read_first_page(
    server: Arc<Server>,
    relation: Relation,
    look: TableLook,
) -> anyhow::Result<FirstPage> {
    let table = server.open_table(relation).await?;
    // The column may be gone since.
    let sort = look.sort.filter(|sort| table.columns.iter().any(|column| column.name == sort.column));
    let sort = sort.map(|SavedSort { column, descending }| Sort { column, descending });
    let mut filters = Filters { typed: look.filter, conditions: look.conditions };
    let mut selection = Selection { sort, ..Selection::default() };
    match filters.text(server.engine(), &table.columns) {
        Ok(text) => selection.filter = text,
        // Its column is gone, or it cannot be read. The view asks again and shows why.
        Err(_) => filters = Filters::default(),
    }
    let (access, mut page) =
        tokio::join!(server.access(&table), server.page(&table, &selection, &Position::Start));
    let is_as_it_comes = selection.filter.is_empty() && selection.sort.is_none();
    if page.is_err() && !is_as_it_comes {
        // A filter that fails would otherwise keep the table shut for good. It stays in its field.
        selection = Selection::default();
        filters = Filters::default();
        page = server.page(&table, &selection, &Position::Start).await;
    }
    // Rows that can be read are shown, whatever is wrong with changing them.
    let access = access.unwrap_or_else(|error| Access::ReadOnly(format!("{error:#}.")));
    Ok(FirstPage { table, access, selection, filters, page: page? })
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.make_shape(window, cx);
        match &self.state {
            State::Opening { .. } => {
                let header = bar(cx)
                    .children(self.header_slot.clone())
                    .child(div().flex_1())
                    .child(Spinner::new().small());
                v_flex().size_full().child(header).child(div().flex_1().bg(theme::well())).into_any_element()
            }
            State::Open => self.render_open(cx).into_any_element(),
            State::Failed(error) => {
                let retry = cx.listener(|view, _: &ClickEvent, _, cx| view.open_again(cx));
                let reason = message(
                    tr!("%{relation} could not be opened", relation = self.relation.name),
                    error.clone(),
                    cx,
                )
                .child(retry_button(retry));
                let header = self.header_slot.clone().map(|slot| bar(cx).child(slot));
                v_flex()
                    .size_full()
                    .children(header)
                    .child(div().flex_1().min_h_0().child(reason))
                    .into_any_element()
            }
        }
    }
}
