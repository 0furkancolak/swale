//! What Claude and other clients want from the person right now, at the bottom of the window: to read rows, or to run
//! a change. It is not a dialog, so nothing is pressed by accident in the middle of typing.

use std::{path::PathBuf, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        v_flex,
    },
    *,
};

use super::{approval::visible, clients::ClientsView, parts::sql, workspace::Workspace};
use crate::{
    connections::Connection,
    mcp::{
        asks::{self, Ask},
        proposals::{self, Proposal},
    },
};

const LOOK_EVERY: Duration = Duration::from_secs(1);

pub struct Requests {
    data_folder: PathBuf,
    connections: Vec<Connection>,
    asks: Vec<Ask>,
    proposals: Vec<Proposal>,
    /// The page about clients knows how a proposal is reviewed and run.
    reviewing: Option<(Entity<ClientsView>, Subscription)>,
    _looking: Task<()>,
}

impl Requests {
    pub fn new(workspace: WeakEntity<Workspace>, data_folder: PathBuf, cx: &mut Context<Self>) -> Self {
        let looking = cx.spawn(async move |requests, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                let Ok(connections) =
                    workspace.read_with(cx, |workspace, _| workspace.connections().to_vec())
                else {
                    return;
                };
                if requests.update(cx, |requests: &mut Self, cx| requests.look(connections, cx)).is_err() {
                    return;
                }
            }
        });
        Self {
            data_folder,
            connections: Vec::new(),
            asks: Vec::new(),
            proposals: Vec::new(),
            reviewing: None,
            _looking: looking,
        }
    }

    fn look(&mut self, connections: Vec<Connection>, cx: &mut Context<Self>) {
        let is_known = |id: &str| connections.iter().any(|connection| connection.id == id);
        let mut asks = asks::list(&asks::folder_in(&self.data_folder));
        asks.retain(|ask| is_known(&ask.connection_id));
        let mut proposals = proposals::list(&proposals::folder_in(&self.data_folder)).unwrap_or_default();
        proposals.retain(|proposal| is_known(&proposal.connection_id));
        if asks != self.asks || proposals != self.proposals {
            (self.asks, self.proposals) = (asks, proposals);
            cx.notify();
        }
        self.connections = connections;
    }

    fn answer(&mut self, ask: &Ask, is_allowed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = asks::answer(&asks::folder_in(&self.data_folder), ask, is_allowed) {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        self.asks.retain(|other| other != ask);
        cx.notify();
    }

    fn review(&mut self, proposal: Proposal, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ClientsView::new(self.connections.clone(), cx));
        let changed = cx.observe_in(&view, window, |_, view, window, cx| {
            if let Some(error) = view.update(cx, |view, _| view.take_error()) {
                window.push_notification(Notification::error(error), cx);
            }
        });
        view.update(cx, |view, cx| view.review(proposal, window, cx));
        self.reviewing = Some((view, changed));
    }

    fn drop_proposal(&mut self, proposal: &Proposal, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = proposals::drop_it(&proposals::folder_in(&self.data_folder), proposal) {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        self.proposals.retain(|other| other != proposal);
        cx.notify();
    }

    fn place(&self, connection_id: &str, database: &str) -> String {
        let connection = self.connections.iter().find(|connection| connection.id == connection_id);
        let Some(connection) = connection else { return String::new() };
        let mut place = format!("{}, {}", visible(&connection.name), tr!(connection.environment_label()));
        if !database.is_empty() {
            place = tr!("%{place}, database %{database}", place, database = visible(database));
        }
        place
    }

    fn row(&self, id: ElementId, title: String, text: &str, buttons: [Button; 2], cx: &App) -> Div {
        let statement = div()
            .id(id)
            .max_h(px(120.))
            .overflow_y_scroll()
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone())
            .child(sql(visible(text).into(), cx));
        v_flex()
            .px_3()
            .py_2()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .children(buttons),
            )
            .child(statement)
    }
}

impl Render for Requests {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let asks = self.asks.iter().enumerate().map(|(index, ask)| {
            let place = self.place(&ask.connection_id, &ask.database);
            let title =
                tr!("%{client} would like to read rows of %{place}", client = visible(&ask.client), place);
            let (allowed, refused) = (ask.clone(), ask.clone());
            let refuse = Button::new(("refuse-rows", index)).ghost().small().label(tr!("Refuse")).on_click(
                cx.listener(move |requests, _, window, cx| requests.answer(&refused, false, window, cx)),
            );
            let allow =
                Button::new(("allow-rows", index)).outline().small().label(tr!("Allow once")).on_click(
                    cx.listener(move |requests, _, window, cx| requests.answer(&allowed, true, window, cx)),
                );
            self.row(("asked", index).into(), title, &ask.wanted, [refuse, allow], cx)
        });
        let proposals = self.proposals.iter().enumerate().map(|(index, proposal)| {
            let place = self.place(&proposal.connection_id, &proposal.database);
            let (client, reason) = (visible(&proposal.client), visible(&proposal.reason));
            let title = tr!("%{client} proposes a change to %{place}: %{reason}", client, place, reason);
            let (reviewed, dropped) = (proposal.clone(), proposal.clone());
            let refuse = Button::new(("drop-change", index)).ghost().small().label(tr!("Drop")).on_click(
                cx.listener(move |requests, _, window, cx| requests.drop_proposal(&dropped, window, cx)),
            );
            let review =
                Button::new(("review-change", index)).outline().small().label(tr!("Review")).on_click(
                    cx.listener(move |requests, _, window, cx| requests.review(reviewed.clone(), window, cx)),
                );
            self.row(("proposed", index).into(), title, &proposal.statement, [refuse, review], cx)
        });
        let rows: Vec<Div> = asks.chain(proposals).collect();
        // Many proposals must not cover the window.
        div().id("client-requests").flex_shrink_0().max_h(px(280.)).overflow_y_scroll().children(rows)
    }
}
