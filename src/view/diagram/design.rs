//! A design: its text on the left, its diagram on the right, and what Claude proposes on top of both.

use std::{sync::Arc, time::Duration};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        highlighter::{Diagnostic, DiagnosticSeverity},
        input::{Editor, EditorState, Input, InputEvent, InputState, Position, Redo, RopeExt as _, Undo},
        label::Label,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        resizable::{h_resizable, resizable_panel},
        v_flex,
    },
    *,
};

use super::{
    canvas::{Canvas, CanvasEvent},
    changes::{ChangesView, StructureChanged},
    claude_bar::{self, ClaudeBar, ClaudeEvent},
    export::{Exported, Format, export, export_menu},
    tools::{Tools, render_notices, tools_strip},
};
use crate::{
    db::Server,
    diagram::{
        claude::Proposal,
        dbml::{Problem, Reading, read},
        drawing::Drawing,
        edit,
        model::{Design, End, Name, Relation, RelationKind},
        sql::Dialect,
        store::{self, Places, SavedDesign, load_places, save_places},
        summary::{Summary, lost_text, summarize},
    },
    view::parts::bar,
};

const SAVE_DELAY: Duration = Duration::from_millis(400);

/// The design is gone, so there is nothing left to show.
pub struct Closed;

/// Waits for the person. Until then the text stays as it was.
struct Pending {
    proposal: Proposal,
    summary: Summary,
}

pub struct DesignView {
    saved: SavedDesign,
    /// What the file held when it was last read or written here.
    saved_text: SharedString,
    server: Option<Arc<Server>>,
    text: Entity<EditorState>,
    tools: Entity<Tools>,
    claude: Entity<ClaudeBar>,
    /// Of the last text that could be read, which is what the diagram shows.
    reading: Reading,
    /// Why the text on screen cannot be read.
    problem: Option<Problem>,
    pending: Option<Pending>,
    changes: Option<(Entity<ChangesView>, Subscription)>,
    /// Claude wrote a part of the text since it was opened.
    is_claudes: bool,
    save_error: Option<String>,
    saving: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Closed> for DesignView {}
impl EventEmitter<StructureChanged> for DesignView {}

impl DesignView {
    pub fn new(
        saved: SavedDesign,
        text: String,
        server: Option<Arc<Server>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let saved_text = SharedString::from(text);
        let (reading, problem) = match read(&saved_text) {
            Ok(reading) => (reading, None),
            Err(problem) => (Reading::default(), Some(problem)),
        };
        let text = cx.new(|cx| {
            EditorState::new(window, cx).line_number(true).soft_wrap(false).default_value(saved_text.clone())
        });
        let drawing = Drawing::of_design(&reading.design, &load_places(&saved.places_name()));
        let canvas = cx.new(|cx| Canvas::new(drawing, true, cx));
        let tools = cx.new(|cx| Tools::new(canvas.clone(), cx));
        let claude = cx.new(|cx| ClaudeBar::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&text, window, |view, _, event, _, cx| {
                if let InputEvent::Change = event {
                    view.on_typed(cx);
                }
            }),
            cx.subscribe_in(&canvas, window, Self::on_canvas),
            cx.subscribe_in(&claude, window, Self::on_claude),
            cx.on_release(|view, cx| view.save(cx)),
            cx.on_app_quit(|view, cx| {
                view.save(cx);
                async {}
            }),
        ];
        let mut view = Self {
            saved,
            saved_text,
            server,
            text,
            tools,
            claude,
            reading,
            problem,
            pending: None,
            changes: None,
            is_claudes: false,
            save_error: None,
            saving: Task::ready(()),
            _subscriptions: subscriptions,
        };
        view.mark_problem(cx);
        view
    }

    pub fn name(&self) -> String {
        self.saved.name()
    }

    pub fn canvas(&self, cx: &App) -> Entity<Canvas> {
        self.tools.read(cx).canvas().clone()
    }

    pub fn text(&self, cx: &App) -> SharedString {
        self.text.read(cx).value()
    }

    /// The diagram may write only into a text that it understands, and nobody while Claude's answer is open.
    fn can_draw(&self, cx: &App) -> bool {
        self.problem.is_none() && !self.is_locked(cx)
    }

    fn is_locked(&self, cx: &App) -> bool {
        self.pending.is_some() || self.claude.read(cx).is_asking()
    }

    // Text to diagram

    fn on_typed(&mut self, cx: &mut Context<Self>) {
        match read(&self.text(cx)) {
            Ok(reading) => {
                let canvas = self.canvas(cx);
                let places = canvas.read(cx).drawing().places();
                let places = carry_places(&self.reading.design, &reading.design, places);
                let drawing = Drawing::of_design(&reading.design, &places);
                self.reading = reading;
                self.problem = None;
                canvas.update(cx, |canvas, cx| canvas.set_drawing(drawing, cx));
            }
            Err(problem) => self.problem = Some(problem),
        }
        self.mark_problem(cx);
        self.saving = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            _ = view.update(cx, |view, cx| {
                view.save(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Underlines the line that cannot be read.
    fn mark_problem(&mut self, cx: &mut Context<Self>) {
        let problem = self.problem.clone();
        self.text.update(cx, |text, cx| {
            let marked = problem.map(|problem| {
                let row = problem.line.saturating_sub(1);
                let length = text.text().slice_line(row).len();
                let line = |column: usize| {
                    Position::new(
                        u32::try_from(row).unwrap_or(u32::MAX),
                        u32::try_from(column).unwrap_or(u32::MAX),
                    )
                };
                Diagnostic::new(line(0)..line(length), problem.message)
                    .with_severity(DiagnosticSeverity::Error)
            });
            if let Some(diagnostics) = text.diagnostics_mut() {
                diagnostics.clear();
                diagnostics.extend(marked);
            }
            cx.notify();
        });
    }

    fn save(&mut self, cx: &mut App) {
        let text = self.text.read(cx).value();
        if text == self.saved_text {
            return;
        }
        let saved = match self.saved.read() {
            // Someone else wrote to the file. Both versions stay.
            Ok(on_disk) if *on_disk != *self.saved_text => store::create(&self.name(), &text).map(|copy| {
                self.save_error =
                    Some(tr!("The file was changed elsewhere, so this is now %{copy}", copy = copy.name()));
                self.saved = copy;
            }),
            _ => self.saved.save(&text).map(|()| self.save_error = None),
        };
        match saved {
            Ok(()) => self.saved_text = text,
            Err(error) => self.save_error = Some(format!("{error:#}")),
        }
    }

    // Diagram to text

    /// An edit like any other, so undo brings back what was there.
    fn write(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.text.update(cx, |editor, cx| editor.replace_all(text, window, cx));
        self.on_typed(cx);
    }

    fn on_canvas(
        &mut self,
        canvas: &Entity<Canvas>,
        event: &CanvasEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CanvasEvent::Moved => {
                let places = canvas.read(cx).drawing().places();
                if let Err(error) = save_places(&self.saved.places_name(), &places) {
                    self.save_error = Some(format!("{error:#}"));
                    cx.notify();
                }
            }
            CanvasEvent::Linked { from, to } if self.can_draw(cx) => {
                if let Some(relation) = relation_between(&self.reading.design, from, to) {
                    let text = edit::add_relation(&self.text(cx), &relation);
                    self.write(text, window, cx);
                }
            }
            CanvasEvent::Opened(name) => self.show_in_text(name, window, cx),
            CanvasEvent::Undo if !self.is_locked(cx) => {
                self.text.focus_handle(cx).dispatch_action(&Undo, window, cx);
            }
            CanvasEvent::Redo if !self.is_locked(cx) => {
                self.text.focus_handle(cx).dispatch_action(&Redo, window, cx);
            }
            CanvasEvent::Linked { .. } | CanvasEvent::Undo | CanvasEvent::Redo => {}
        }
    }

    fn table_position(&self, name: &Name) -> Option<usize> {
        self.reading.design.tables.iter().position(|table| table.name == *name)
    }

    fn show_in_text(&mut self, name: &Name, window: &mut Window, cx: &mut Context<Self>) {
        if self.problem.is_some() {
            return;
        }
        let Some(position) = self.table_position(name) else { return };
        let start = self.reading.places[position].range.start;
        self.text.update(cx, |text, cx| {
            let line = text.text().offset_to_position(start);
            text.set_cursor_position(line, window, cx);
        });
    }

    fn add_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_draw(cx) {
            let (text, name) = edit::add_table(&self.text(cx), &self.reading);
            self.write(text, window, cx);
            self.canvas(cx).update(cx, |canvas, cx| canvas.show_table(&name, cx));
            self.show_in_text(&name, window, cx);
        }
    }

    fn add_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.canvas(cx).read(cx).selected().cloned();
        let Some(name) = selected.filter(|_| self.can_draw(cx)) else { return };
        if let Some(position) = self.table_position(&name) {
            let text = edit::add_column(&self.text(cx), &self.reading, position);
            self.write(text, window, cx);
            self.show_in_text(&name, window, cx);
        }
    }

    // Claude

    fn on_claude(
        &mut self,
        claude: &Entity<ClaudeBar>,
        event: &ClaudeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ClaudeEvent::Requested(_) if self.pending.is_some() => {}
            ClaudeEvent::Requested(request) => {
                let task = claude_bar::Task {
                    engine: self.dialect().unwrap_or(Dialect::Postgres).label().to_owned(),
                    text: self.text(cx).to_string(),
                    request: request.clone(),
                };
                claude.update(cx, |claude, cx| claude.ask(task, cx));
                cx.notify();
            }
            ClaudeEvent::Proposed(proposal) => self.show_proposal(proposal.clone(), window, cx),
        }
    }

    /// Shows what would change. Nothing changes before `accept`.
    pub fn show_proposal(&mut self, proposal: Proposal, window: &mut Window, cx: &mut Context<Self>) {
        let old_text = self.text(cx);
        let mut summary = summarize(&self.reading.design, &proposal.design);
        // It was read once already, so it can be read again.
        let notices = read(&proposal.text).map(|reading| reading.notices).unwrap_or_default();
        summary.removed.extend(lost_text((&old_text, &self.reading.notices), (&proposal.text, &notices)));
        if self.problem.is_some() {
            summary.removed.push(tr!("The text as it is now, which cannot be read"));
        }
        let canvas = self.canvas(cx);
        let places = canvas.read(cx).drawing().places();
        let drawing = Drawing::of_difference(&self.reading.design, &proposal.design, &places);
        canvas.update(cx, |canvas, cx| {
            canvas.set_drawing(drawing, cx);
            canvas.fit(cx);
        });
        // Away from the text, where Enter would do something.
        canvas.focus_handle(cx).focus(window, cx);
        self.changes = None;
        self.pending = Some(Pending { proposal, summary });
        cx.notify();
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.take() else { return };
        self.is_claudes = true;
        self.write(pending.proposal.text, window, cx);
        self.claude.update(cx, |claude, cx| claude.clear_request(window, cx));
    }

    fn reject(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        let canvas = self.canvas(cx);
        let places = canvas.read(cx).drawing().places();
        let drawing = Drawing::of_design(&self.reading.design, &places);
        canvas.update(cx, |canvas, cx| canvas.set_drawing(drawing, cx));
        cx.notify();
    }

    // Database

    fn dialect(&self) -> Option<Dialect> {
        self.reading.design.database_type.as_deref().and_then(Dialect::of_label)
    }

    fn show_changes(&mut self, cx: &mut Context<Self>) {
        if self.can_draw(cx) {
            let (design, server) = (self.reading.design.clone(), self.server.clone());
            let dialect = self.dialect().unwrap_or(Dialect::Postgres);
            let is_claudes = self.is_claudes;
            let changes = cx.new(|cx| ChangesView::new(design, dialect, server, is_claudes, cx));
            let ran = cx.subscribe(&changes, |_, _, StructureChanged, cx| cx.emit(StructureChanged));
            self.changes = Some((changes, ran));
            cx.notify();
        }
    }

    // The file

    fn export(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let exported = Exported {
            name: self.name(),
            drawing: Drawing::clone(self.canvas(cx).read(cx).drawing()),
            design: self.reading.design.clone(),
            text: self.text(cx).to_string(),
            dialect: Some(self.dialect().unwrap_or(Dialect::Postgres)),
        };
        export(exported, format, window, cx);
    }

    fn ask_for_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| InputState::new(window, cx).default_value(self.name()));
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (view, typed) = (view.clone(), field.clone());
            dialog
                .title(tr!("Rename design"))
                .w(px(420.))
                .child(Input::new(&field).id("design-name").aria_label(tr!("Name")))
                .on_ok(move |_, window, cx| {
                    let name = typed.read(cx).value();
                    let renamed = view.update(cx, |view, cx| {
                        cx.notify();
                        view.saved.rename(&name)
                    });
                    if let Ok(Err(error)) = renamed {
                        window.push_notification(Notification::error(format!("{error:#}")), cx);
                        return false;
                    }
                    true
                })
        });
    }

    fn move_to_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(cx);
        match self.saved.move_to_trash() {
            Ok(()) => {
                // Or leaving would write the file again.
                self.saved_text = self.text(cx);
                self.saving = Task::ready(());
                cx.emit(Closed);
            }
            Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
        }
    }

    // Rendering

    /// `menu` chooses between the diagrams and stands first in the strip.
    pub fn render_with(&mut self, menu: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        if let Some((changes, _)) = &self.changes {
            let back = Button::new("back-to-design")
                .ghost()
                .small()
                .icon(IconName::ArrowLeft)
                .label(self.name())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.changes = None;
                    cx.notify();
                }));
            let strip = bar(cx).pl_1().child(back);
            let content = div().flex_1().min_h_0().child(changes.clone());
            return v_flex().size_full().child(strip).child(content).into_any_element();
        }
        let panes = h_resizable("design-panes")
            .child(
                resizable_panel().size(px(400.)).size_range(px(240.)..px(900.)).child(self.render_editor(cx)),
            )
            .child(resizable_panel().child(self.canvas(cx)));
        v_flex()
            .size_full()
            .child(self.render_strip(menu, cx))
            .child(self.claude.clone())
            .children(self.pending.as_ref().map(|pending| render_pending(pending, cx)))
            .child(div().flex_1().min_h_0().child(panes))
            .into_any_element()
    }

    fn render_strip(&self, menu: AnyElement, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let can_draw = self.can_draw(cx);
        let has_selection = self.canvas(cx).read(cx).selected().is_some();
        let button = |id: &'static str, label: String| Button::new(id).ghost().small().label(label);
        let add_table = button("add-table", tr!("Table"))
            .icon(IconName::Plus)
            .accessibility_label(tr!("Add table"))
            .disabled(!can_draw)
            .on_click(cx.listener(|view, _, window, cx| view.add_table(window, cx)));
        let add_column = button("add-column", tr!("Column"))
            .icon(IconName::Plus)
            .accessibility_label(tr!("Add column"))
            .disabled(!can_draw || !has_selection)
            .on_click(cx.listener(|view, _, window, cx| view.add_column(window, cx)));
        let changes =
            button("show-changes", if self.server.is_some() { tr!("Compare") } else { "SQL".to_owned() })
                .disabled(!can_draw)
                .on_click(cx.listener(|view, _, _, cx| view.show_changes(cx)));
        let notices: Vec<_> = self.reading.notices.iter().map(ToString::to_string).collect();
        let tools = tools_strip(&self.tools)
            .children(render_notices(&notices, cx))
            .child(add_table)
            .child(add_column)
            .child(changes)
            .child(export_menu(cx.entity().downgrade(), Self::export))
            .child(self.render_file_menu(cx));
        bar(cx).pl_1().child(menu).child(tools)
    }

    fn render_file_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity().downgrade();
        let button = Button::new("design-file")
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .accessibility_label(tr!("Rename or remove this design"));
        button.dropdown_menu(move |menu, _, _| {
            let on_click = |action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                let view = view.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    _ = view.update(cx, |view, cx| action(view, window, cx));
                }
            };
            menu.item(
                PopupMenuItem::new(tr!("Rename…"))
                    .icon(IconName::Pencil)
                    .on_click(on_click(Self::ask_for_name)),
            )
            .item(
                PopupMenuItem::new(tr!("Move to trash"))
                    .icon(IconName::Trash)
                    .on_click(on_click(Self::move_to_trash)),
            )
        })
    }

    fn render_editor(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let editor = Editor::new(&self.text)
            .appearance(false)
            .aria_label(tr!("Design as DBML"))
            .readonly(self.is_locked(cx))
            .h(relative(1.))
            .text_sm()
            .font_family(theme.mono_font_family.clone());
        let trouble = self.problem.as_ref().map(ToString::to_string).or_else(|| self.save_error.clone());
        let trouble = trouble.map(|trouble| {
            let text = Label::new(trouble).id("design-problem").selectable(true).text_xs();
            div().px_3().py_2().border_t_1().border_color(theme.border).child(text.text_color(theme.danger))
        });
        v_flex().size_full().child(div().flex_1().min_h_0().child(editor)).children(trouble)
    }
}

/// What Claude wants, deletions first and in red.
fn render_pending(pending: &Pending, cx: &mut Context<DesignView>) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let list = |title: String, items: &[String], color: Hsla| {
        (!items.is_empty()).then(|| {
            let items = items.iter().cloned().map(|item| div().child(item));
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .text_color(color)
                .child(div().font_medium().child(format!("{title} {}", items.len())))
                .children(items)
        })
    };
    let summary = &pending.summary;
    let count = summary.removed.len();
    let label = match count {
        0 => tr!("Accept"),
        1 => tr!("Accept and remove 1"),
        _ => tr!("Accept and remove %{count}", count),
    };
    let accept = Button::new("accept-design").small().label(label).disabled(summary.is_empty());
    let accept = if count == 0 { accept.primary() } else { accept.danger() };
    let reject = Button::new("reject-design").outline().small().label(tr!("Reject"));
    let lists = h_flex()
        .id("proposed-changes")
        .items_start()
        .gap_4()
        .max_h(px(180.))
        .overflow_y_scroll()
        .children(list(tr!("Removes"), &summary.removed, theme.danger))
        .children(list(tr!("Changes"), &summary.changed, crate::theme::number()))
        .children(list(tr!("Adds"), &summary.added, theme.link));
    let explanation =
        Label::new(pending.proposal.explanation.clone()).id("design-explanation").selectable(true);
    let nothing = summary.is_empty().then(|| div().child(tr!("Nothing changes.")));
    let buttons = h_flex()
        .gap_2()
        .child(reject.on_click(cx.listener(|view, _, _, cx| view.reject(cx))))
        .child(accept.on_click(cx.listener(|view, _, window, cx| view.accept(window, cx))));
    v_flex()
        .id("proposal")
        .flex_shrink_0()
        .p_3()
        .gap_3()
        .text_sm()
        .border_b_1()
        .border_color(theme.border)
        .child(explanation)
        .children(nothing)
        .child(lists)
        .child(buttons)
}

/// Keeps a table where it is while its name is being typed.
fn carry_places(old: &Design, new: &Design, mut places: Places) -> Places {
    if old.tables.len() == new.tables.len() {
        for (before, after) in old.tables.iter().zip(&new.tables) {
            let is_renamed = old.table(&after.name).is_none() && new.table(&before.name).is_none();
            if let Some(place) = places.get(&before.name.to_string()).copied().filter(|_| is_renamed) {
                places.insert(after.name.to_string(), place);
            }
        }
    }
    places
}

/// The key goes to the end that can repeat. None if the two are connected already.
fn relation_between(design: &Design, from: &(Name, String), to: &(Name, String)) -> Option<Relation> {
    let is_unique =
        |(table, column): &(Name, String)| design.table(table).is_some_and(|table| table.is_unique(column));
    let (from, to) = if is_unique(from) && !is_unique(to) { (to, from) } else { (from, to) };
    let end = |(table, column): &(Name, String)| End {
        table: table.clone(),
        columns: vec![column.clone()],
        is_optional: false,
    };
    let kind = if is_unique(from) { RelationKind::OneToOne } else { RelationKind::ManyToOne };
    let (from, to) = (end(from), end(to));
    let is_there = design.relations.iter().any(|one| {
        let ends = (&one.from.table, &one.from.columns, &one.to.table, &one.to.columns);
        ends == (&from.table, &from.columns, &to.table, &to.columns)
            || ends == (&to.table, &to.columns, &from.table, &from.columns)
    });
    (!is_there).then_some(Relation {
        name: None,
        from,
        to,
        kind,
        on_delete: None,
        on_update: None,
        color: None,
        note: None,
        is_inactive: false,
    })
}

#[cfg(test)]
mod tests {
    // Not everything, because gpui has a `test` of its own.
    use super::{Drawing, Name, Places, RelationKind, carry_places, read, relation_between};

    #[test]
    fn a_drawn_line_puts_the_key_on_the_side_that_repeats() {
        let design = read("Table a {\n id int [pk]\n}\nTable b {\n id int [pk]\n a int\n}").unwrap().design;
        let end = |table: &str, column: &str| (Name::plain(table), column.to_owned());
        let drawn_backwards = relation_between(&design, &end("a", "id"), &end("b", "a")).unwrap();
        assert_eq!(
            (drawn_backwards.from.table.name.as_str(), drawn_backwards.kind),
            ("b", RelationKind::ManyToOne)
        );
        let mut connected = design.clone();
        connected.relations.push(drawn_backwards);
        assert_eq!(relation_between(&connected, &end("b", "a"), &end("a", "id")), None);
        let between_keys = relation_between(&design, &end("a", "id"), &end("b", "id")).unwrap();
        assert_eq!(between_keys.kind, RelationKind::OneToOne);
    }

    #[test]
    fn a_table_stays_where_it_is_while_it_gets_a_name() {
        let design = |text: &str| read(text).unwrap().design;
        let old = design("Table a {\n id int\n}\nTable b {\n id int\n}");
        let new = design("Table a {\n id int\n}\nTable bo {\n id int\n}");
        let places = Drawing::of_design(&old, &Places::new()).places();
        assert_eq!(carry_places(&old, &new, places.clone())["bo"], places["b"]);
    }
}
