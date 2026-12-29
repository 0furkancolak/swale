//! Problems found in the open database, each with why it matters and a statement that fixes it.

use std::{rc::Rc, sync::Arc};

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
    keys::ReloadPage,
    parts::{bar, error_text, message, sql},
};
use crate::{
    assets::ASK,
    db::Server,
    health::{self, CheckResult, Finding, Findings, Severity, shown},
    runtime, theme,
};

/// A question about a finding, for the assistant.
pub struct AskAbout(pub String);

enum State {
    Examining { _task: Task<()> },
    Examined(Rc<Vec<CheckResult>>),
    Failed(String),
}

pub struct HealthView {
    server: Arc<Server>,
    state: State,
}

impl EventEmitter<AskAbout> for HealthView {}

impl HealthView {
    pub fn new(server: Arc<Server>, cx: &mut Context<Self>) -> Self {
        let state = Self::examine(&server, cx);
        Self { server, state }
    }

    fn examine(server: &Arc<Server>, cx: &mut Context<Self>) -> State {
        let server = server.clone();
        let results = runtime::spawn(cx, async move { Ok(health::examine(&server).await) });
        let task = cx.spawn(async move |view, cx| {
            let results = results.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.state = match results {
                    Ok(results) => State::Examined(Rc::new(results)),
                    Err(error) => State::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        });
        State::Examining { _task: task }
    }

    /// None while it is looking, and when it could not.
    pub fn results(&self) -> Option<&[CheckResult]> {
        if let State::Examined(results) = &self.state { Some(results) } else { None }
    }

    pub fn examine_again(&mut self, cx: &mut Context<Self>) {
        self.state = Self::examine(&self.server, cx);
        cx.notify();
    }

    fn render_results(&self, results: &[CheckResult], cx: &mut Context<Self>) -> AnyElement {
        if results.is_empty() {
            let detail = tr!("There are no checks for %{engine} yet.", engine = self.server.engine().label());
            return message(tr!("Nothing to check"), detail, cx).into_any_element();
        }
        let mut problems = Vec::new();
        let mut unchecked = Vec::new();
        for result in results {
            match &result.findings {
                Ok(findings) if !findings.list.is_empty() => problems.push((result, findings)),
                Ok(_) => {}
                Err(error) => unchecked.push(format!("{}: {error:#}", tr!(result.check.title))),
            }
        }
        if problems.is_empty() && unchecked.is_empty() {
            let detail = tr!("All %{count} checks passed.", count = results.len());
            return message(tr!("No problems found"), detail, cx).into_any_element();
        }
        problems.sort_by_key(|(result, _)| result.check.severity);
        let passed = results.len() - problems.len() - unchecked.len();
        let mut next_id = 0;
        let sections: Vec<_> = problems
            .into_iter()
            .map(|(result, findings)| self.render_problem(result, findings, &mut next_id, cx))
            .collect();
        let muted = cx.theme().muted_foreground;
        let could_not_check = unchecked.into_iter().map(|error| error_text("unchecked", error, cx));
        let column = v_flex()
            .w_full()
            .max_w(px(860.))
            .p_3()
            .gap_6()
            .children(sections)
            .children(could_not_check)
            .child(div().text_sm().text_color(muted).child(tr!("%{passed} other checks passed.", passed)));
        div().size_full().overflow_y_scrollbar().child(column).into_any_element()
    }

    fn render_problem(
        &self,
        result: &CheckResult,
        findings: &Findings,
        next_id: &mut usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let urgent = (result.check.severity == Severity::Urgent)
            .then(|| div().text_xs().text_color(theme.danger).child(tr!("Urgent")));
        let heading = v_flex()
            .gap_1()
            .child(
                h_flex().gap_2().child(div().font_medium().child(tr!(result.check.title))).children(urgent),
            )
            .child(div().text_sm().text_color(muted).child(tr!(result.check.reason)));
        let rows: Vec<_> = findings
            .list
            .iter()
            .enumerate()
            .map(|(index, finding)| {
                *next_id += 1;
                self.render_finding(*next_id, result.check.title, finding, cx)
                    .when(index > 0, |this| this.border_t_1().border_color(border))
            })
            .collect();
        let more = findings
            .has_more
            .then(|| div().px_3().py_2().text_xs().text_color(muted).child(tr!("There are more of these.")));
        v_flex()
            .gap_2()
            .child(heading)
            .child(v_flex().border_1().border_color(border).overflow_hidden().children(rows).children(more))
    }

    fn render_finding(&self, id: usize, title: &str, finding: &Finding, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        // For Claude, so in English.
        let mut question = format!("{title}: {}, {}. What should I do?", finding.place, finding.detail);
        if let Some(fix) = &finding.fix {
            question.push_str(&format!(" The suggested statement is: {fix}"));
        }
        let ask = Button::new(("ask-about", id))
            .ghost()
            .small()
            .icon(Icon::empty().path(ASK))
            .tooltip(tr!("Ask AI"))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AskAbout(question.clone()))));
        let fix = finding.fix.clone().map(|fix| {
            let copied = fix.clone();
            let copy = Button::new(("copy-fix", id))
                .ghost()
                .small()
                .icon(IconName::Copy)
                .tooltip(tr!("Copy the fix"))
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())));
            let text = div().flex_1().min_w_0().text_xs().font_family(mono).child(sql(fix.into(), cx));
            h_flex().gap_2().child(text).child(copy)
        });
        v_flex()
            .px_3()
            .py_2()
            .gap_1()
            .bg(theme::well())
            .child(
                h_flex()
                    .gap_3()
                    .text_sm()
                    .child(div().flex_shrink_0().child(finding.place.clone()))
                    .child(
                        div().flex_1().min_w_0().truncate().text_color(muted).child(shown(&finding.detail)),
                    )
                    .child(ask),
            )
            .children(fix)
    }
}

impl Render for HealthView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_examining = matches!(self.state, State::Examining { .. });
        let again = Button::new("examine-again")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .tooltip_with_action(tr!("Check again"), &ReloadPage, None)
            .loading(is_examining)
            .on_click(cx.listener(|view, _, _, cx| view.examine_again(cx)));
        let header = bar(cx).justify_between().child(div().font_medium().child(tr!("Health"))).child(again);
        let content = match &self.state {
            State::Examining { .. } => {
                message(tr!("Looking for problems"), "", cx).child(Spinner::new()).into_any_element()
            }
            State::Examined(results) => {
                let results = results.clone();
                self.render_results(&results, cx)
            }
            State::Failed(error) => {
                message(tr!("The database could not be checked"), error.clone(), cx).into_any_element()
            }
        };
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(content))
    }
}
