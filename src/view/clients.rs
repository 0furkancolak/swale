//! What AI clients on this computer may see, what they proposed, and how to add Swale to them.

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        clipboard::Clipboard,
        h_flex,
        notification::Notification,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement as _,
        switch::Switch,
        v_flex,
    },
    *,
};

use super::{
    approval::{self, visible},
    parts::{bar, error_text, sql},
};
use crate::{
    connections::{ClientAccess, Connection, Environment},
    db::Server,
    guard::{Approval, Author, Change, Place, Undo},
    mcp::{
        proposals::{self, Outcome, Proposal},
        settings::{Settings, setup_commands},
    },
    runtime, undo,
};

/// What `Server::run_and_change` keeps of an answer. Only the number of rows is shown here.
const MAX_ROWS: usize = 1;

/// The person allowed or forbade something. Whoever keeps the list of connections has to save it.
pub struct AccessChanged {
    pub connection_id: String,
    pub access: ClientAccess,
}

pub struct ClientsView {
    connections: Vec<Connection>,
    settings: Settings,
    proposals: Vec<Proposal>,
    error: Option<String>,
    /// One proposal is being opened or run.
    is_busy: bool,
}

impl EventEmitter<AccessChanged> for ClientsView {}

impl ClientsView {
    pub fn new(connections: Vec<Connection>, _: &mut Context<Self>) -> Self {
        let mut view = Self {
            connections,
            settings: Settings::load(),
            proposals: Vec::new(),
            error: None,
            is_busy: false,
        };
        view.read_proposals();
        view
    }

    fn read_proposals(&mut self) {
        match proposals::folder().and_then(|folder| proposals::list(&folder)) {
            Ok(proposals) => self.proposals = proposals,
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.read_proposals();
        cx.notify();
    }

    fn set_access(&mut self, connection_id: String, access: ClientAccess, cx: &mut Context<Self>) {
        if let Some(connection) = self.connections.iter_mut().find(|own| own.id == connection_id) {
            connection.client_access = access;
        }
        cx.emit(AccessChanged { connection_id, access });
        cx.notify();
    }

    fn show_designs(&mut self, shows_designs: bool, cx: &mut Context<Self>) {
        let settings = Settings { shows_designs };
        match settings.save() {
            Ok(()) => self.settings = settings,
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    fn drop_proposal(&mut self, proposal: &Proposal, cx: &mut Context<Self>) {
        let removed = proposals::folder().and_then(|folder| proposals::drop_it(&folder, proposal));
        self.error = removed.err().map(|error| format!("{error:#}"));
        self.read_proposals();
        cx.notify();
    }

    /// For whoever shows it in another place.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    // Running a proposal

    /// Opens the database, and then shows the change in the dialog that every change goes through.
    pub fn review(&mut self, proposal: Proposal, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self.connections.iter().find(|own| own.id == proposal.connection_id) else {
            return;
        };
        let connection = connection.clone();
        let opening = runtime::spawn(cx, open_server(connection.clone(), proposal.database.clone()));
        self.is_busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let opened = opening.await;
            _ = view.update_in(cx, |view, window, cx| {
                view.is_busy = false;
                match opened {
                    Ok((server, database)) => {
                        approval::opened(&server, Place::new(connection, database), cx);
                        ask_about(proposal, &server, window, cx);
                    }
                    Err(error) => view.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run(
        &mut self,
        proposal: Proposal,
        server: Arc<Server>,
        approval: Approval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // It goes before the change runs, so it can never run twice.
        let removed = proposals::folder().and_then(|folder| proposals::remove(&folder, &proposal));
        if let Err(error) = removed {
            self.error = Some(format!("{error:#}"));
            return cx.notify();
        }
        self.read_proposals();
        self.is_busy = true;
        let running = runtime::spawn(cx, async move { server.run_and_change(approval, MAX_ROWS).await });
        cx.spawn_in(window, async move |view, cx| {
            let ran = running.await;
            let outcome = if ran.is_ok() { Outcome::Ran } else { Outcome::Failed };
            // Only the client misses something without it.
            _ = proposals::folder().and_then(|folder| proposals::note_outcome(&folder, &proposal, outcome));
            _ = view.update_in(cx, |view, window, cx| {
                view.is_busy = false;
                match ran {
                    Ok(_) => window.push_notification(Notification::success(tr!("The change ran")), cx),
                    Err(error) => view.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Rendering

    fn render_connection(&self, index: usize, connection: &Connection, cx: &mut Context<Self>) -> Div {
        const CHOICES: [(ClientAccess, &str); 3] = [
            (ClientAccess::Nothing, phrase!("Nothing")),
            (ClientAccess::Structure, phrase!("Structure")),
            (ClientAccess::Rows, phrase!("Structure and rows")),
        ];
        let id = connection.id.clone();
        let selected = CHOICES.iter().position(|(access, _)| *access == connection.client_access);
        let choices = RadioGroup::horizontal(("client-access", index))
            .children(
                CHOICES
                    .iter()
                    .enumerate()
                    .map(|(position, (_, label))| Radio::new(position).label(tr!(label))),
            )
            .selected_index(selected)
            .on_change(cx.listener(move |view, position: &usize, _, cx| {
                if let Some((access, _)) = CHOICES.get(*position) {
                    view.set_access(id.clone(), *access, cx);
                }
            }));
        let is_harmless =
            matches!(connection.environment, Some(Environment::Staging | Environment::Development));
        let warning = (connection.client_access == ClientAccess::Rows && !is_harmless).then(|| {
            let text =
                tr!("Clients can now read real rows here, and send them to the company behind their model.");
            div().text_sm().text_color(cx.theme().danger).child(text)
        });
        let title = h_flex()
            .gap_2()
            .child(div().font_medium().child(visible(&connection.name)))
            .child(self.muted(tr!(connection.environment_label()), cx));
        v_flex()
            .px_3()
            .py_2()
            .gap_1()
            .child(h_flex().justify_between().gap_4().child(title).child(choices))
            .children(warning)
    }

    fn render_proposal(&self, index: usize, proposal: &Proposal, cx: &mut Context<Self>) -> Div {
        let connection = self.connections.iter().find(|own| own.id == proposal.connection_id);
        let mut place = connection.map_or(tr!("A connection that is gone"), |own| visible(&own.name));
        if !proposal.database.is_empty() {
            place = tr!("%{place}, database %{database}", place, database = visible(&proposal.database));
        }
        let (reviewed, dropped) = (proposal.clone(), proposal.clone());
        let review = Button::new(("review-proposal", index))
            .outline()
            .small()
            .label(tr!("Review"))
            .disabled(self.is_busy || connection.is_none())
            .on_click(cx.listener(move |view, _, window, cx| view.review(reviewed.clone(), window, cx)));
        let remove = Button::new(("drop-proposal", index))
            .ghost()
            .small()
            .icon(IconName::Trash)
            .tooltip(tr!("Drop this proposal"))
            .on_click(cx.listener(move |view, _, _, cx| view.drop_proposal(&dropped, cx)));
        let copy = Clipboard::new(("copy-proposal", index)).value(proposal.statement.clone());
        let statement = div()
            .id(("proposed-statement", index))
            .max_h(px(200.))
            .overflow_y_scroll()
            .p_2()
            .bg(crate::theme::well())
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone())
            .child(sql(visible(&proposal.statement).into(), cx));
        let author = tr!(
            "%{client} says: %{reason}",
            client = visible(&proposal.client),
            reason = visible(&proposal.reason)
        );
        v_flex()
            .px_3()
            .py_2()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().font_medium().child(place))
                    .child(h_flex().gap_1().child(copy).child(remove).child(review)),
            )
            .child(self.muted(author, cx))
            .child(statement)
    }

    fn render_setup(&self, cx: &App) -> Vec<Div> {
        let commands = match setup_commands() {
            Ok(commands) => commands,
            Err(error) => return vec![div().child(error_text("setup-error", format!("{error:#}"), cx))],
        };
        let rows = commands.into_iter().map(|(client, command)| {
            let copy =
                Clipboard::new(SharedString::from(format!("copy-setup-{client}"))).value(command.clone());
            let mono = cx.theme().mono_font_family.clone();
            v_flex()
                .px_3()
                .py_2()
                .gap_1()
                .child(h_flex().justify_between().child(div().font_medium().child(client)).child(copy))
                .child(div().text_sm().font_family(mono).child(command))
        });
        rows.collect()
    }

    fn muted(&self, text: impl Into<SharedString>, cx: &App) -> Div {
        div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
    }

    fn section(&self, title: String, detail: String, rows: Vec<Div>, cx: &App) -> Div {
        let border = cx.theme().border;
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| if index == 0 { row } else { row.border_t_1().border_color(border) });
        let list = v_flex().border_1().border_color(border).children(rows);
        v_flex().gap_2().child(div().font_medium().child(title)).child(self.muted(detail, cx)).child(list)
    }
}

/// `on_approved` runs only after the person confirmed it.
fn ask_about(proposal: Proposal, server: &Arc<Server>, window: &mut Window, cx: &mut Context<ClientsView>) {
    let (server, statement) = (server.clone(), proposal.statement.clone());
    let looked = runtime::spawn(cx, {
        let server = server.clone();
        async move { Ok(server.outlook_of_statement(&statement).await) }
    });
    cx.spawn_in(window, async move |view, cx| {
        let outlook = looked.await.unwrap_or_else(undo::why_not);
        _ = cx.update(|window, cx| {
            let change = Change {
                statements: vec![proposal.statement.clone()],
                // The client may say anything, and Swale has not counted.
                rows: None,
                table: None,
                undo: Undo::Stays,
                author: Author::Client(proposal.client.clone()),
                outlook,
                more: None,
            };
            let run_on = server.clone();
            approval::ask(change, &server, window, cx, move |approval, window, cx| {
                _ = view.update(cx, |view, cx| view.run(proposal, run_on, approval, window, cx));
            });
        });
    })
    .detach();
}

async fn open_server(connection: Connection, database: String) -> anyhow::Result<(Arc<Server>, String)> {
    let server = connection.open(&database).await?;
    let database = server.current_database().await?;
    Ok((server, database))
}

impl Render for ClientsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reload = Button::new("reload-proposals")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .tooltip(tr!("Look for new proposals"))
            .on_click(cx.listener(|view, _, _, cx| view.reload(cx)));
        let connections = self.connections.clone();
        let mut access: Vec<Div> = connections
            .iter()
            .enumerate()
            .map(|(index, connection)| self.render_connection(index, connection, cx))
            .collect();
        let designs = Switch::new("client-designs")
            .label(tr!("Saved designs"))
            .checked(self.settings.shows_designs)
            .on_change(cx.listener(|view, shows: &bool, _, cx| view.show_designs(*shows, cx)));
        access.push(h_flex().px_3().py_2().child(designs));
        let proposals = self.proposals.clone();
        let mut waiting: Vec<Div> = proposals
            .iter()
            .enumerate()
            .map(|(index, proposal)| self.render_proposal(index, proposal, cx))
            .collect();
        if waiting.is_empty() {
            waiting.push(div().px_3().py_2().child(self.muted(tr!("Nothing waits for you."), cx)));
        }
        let column = v_flex()
            .w_full()
            .max_w(px(860.))
            .p_3()
            .gap_6()
            .children(self.error.clone().map(|error| error_text("clients-error", error, cx)))
            .child(self.section(
                tr!("What clients may see"),
                tr!("Claude Code, Codex and other MCP clients on this computer. They never get a host, a login or a \
                 password, and they cannot change anything."),
                access,
                cx,
            ))
            .child(self.section(
                tr!("Proposed changes"),
                tr!("Clients can write a statement down for you. It runs only after you review it."),
                waiting,
                cx,
            ))
            .child(self.section(
                tr!("Add Swale to a client"),
                tr!("Run one of these once in a terminal. Swale does not change the settings of your clients."),
                self.render_setup(cx),
                cx,
            ));
        v_flex()
            .size_full()
            .child(bar(cx).justify_between().child(tr!("AI clients")).child(reload))
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(column))
    }
}
