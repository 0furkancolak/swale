//! The queries that cost the server the most time, each a click away from the editor and from Claude.

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    health::AskAbout,
    parts::{bar, message, sql},
};
use crate::{
    assets::ASK,
    db::Server,
    language::in_english,
    runtime,
    slow::{self, SlowQuery},
};

/// The person wants it in the editor. It does not run by itself.
pub struct OpenSlowQuery(pub String);

enum State {
    Reading { _task: Task<()> },
    Read(Vec<SlowQuery>),
    Failed(String),
}

pub struct SlowQueries {
    server: Arc<Server>,
    state: State,
}

impl EventEmitter<AskAbout> for SlowQueries {}
impl EventEmitter<OpenSlowQuery> for SlowQueries {}

impl SlowQueries {
    pub fn new(server: Arc<Server>, cx: &mut Context<Self>) -> Self {
        let state = Self::read(&server, cx);
        Self { server, state }
    }

    fn read(server: &Arc<Server>, cx: &mut Context<Self>) -> State {
        let server = server.clone();
        let read = runtime::spawn(cx, async move { slow::read(&server).await });
        State::Reading {
            _task: cx.spawn(async move |view, cx| {
                let read = read.await;
                _ = view.update(cx, |view: &mut Self, cx| {
                    view.state = match read {
                        Ok(queries) => State::Read(queries),
                        Err(error) => State::Failed(format!("{error:#}")),
                    };
                    cx.notify();
                });
            }),
        }
    }

    fn render_query(&self, index: usize, query: &SlowQuery, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border, mono) = (theme.muted_foreground, theme.border, theme.mono_font_family.clone());
        let question = format!(
            "This query costs the server a lot of time ({}). Why is it slow, and how can it be made faster? Say \
             which index or rewrite would help, and propose it as a change if it needs one.\n\n{}",
            in_english(|| query.detail()),
            query.text
        );
        let text = query.text.clone();
        let open = Button::new(("open-slow-query", index))
            .ghost()
            .small()
            .label(tr!("Open"))
            .tooltip(tr!("Open it as a query, for its plan or an edit"))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenSlowQuery(text.clone()))));
        let ask = Button::new(("ask-about-query", index))
            .ghost()
            .small()
            .icon(Icon::empty().path(ASK))
            .tooltip(tr!("Ask AI how to make it faster"))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AskAbout(question.clone()))));
        let shown = div()
            .id(("slow-query", index))
            .max_h(px(110.))
            .overflow_y_scroll()
            .text_sm()
            .font_family(mono)
            .child(sql(query.text.clone().into(), cx));
        v_flex()
            .px_3()
            .py_2()
            .gap_1()
            .when(index > 0, |this| this.border_t_1().border_color(border))
            .child(
                h_flex()
                    .gap_1()
                    .child(div().flex_1().text_sm().text_color(muted).child(query.detail()))
                    .child(open)
                    .child(ask),
            )
            .child(shown)
    }
}

impl Render for SlowQueries {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let again = Button::new("read-slow-queries")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .tooltip(tr!("Read again"))
            .loading(matches!(self.state, State::Reading { .. }))
            .on_click(cx.listener(|view, _, _, cx| {
                view.state = Self::read(&view.server, cx);
                cx.notify();
            }));
        let content = match &self.state {
            State::Reading { .. } => message(tr!("Reading the list of the server"), "", cx)
                .child(Spinner::new())
                .into_any_element(),
            State::Failed(error) => {
                let detail = format!("{}\n\n{error}", slow::how_to_turn_on(self.server.engine()));
                message(tr!("The server does not show its queries"), detail, cx).into_any_element()
            }
            State::Read(queries) if queries.is_empty() => {
                message(tr!("No queries yet"), tr!("The server has not written any down."), cx)
                    .into_any_element()
            }
            State::Read(queries) => {
                let rows: Vec<Div> = queries
                    .iter()
                    .enumerate()
                    .map(|(index, query)| self.render_query(index, query, cx))
                    .collect();
                div().size_full().overflow_y_scrollbar().children(rows).into_any_element()
            }
        };
        let header =
            bar(cx).justify_between().child(div().font_medium().child(tr!("Slow queries"))).child(again);
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(content))
    }
}
