//! A query plan as a list of steps, with the slow ones standing out.

use gpui_kit::{
    component::{ActiveTheme as _, h_flex, scroll::ScrollableElement as _, v_flex},
    *,
};

use super::super::format::group_thousands;
use crate::{theme, workbench::explain::Step};

/// A step that takes this much of the whole by itself is where to look first.
const SLOW_SHARE: f64 = 0.25;
const INDENT: Pixels = px(16.);
const BAR_WIDTH: Pixels = px(96.);

pub fn render_plan(steps: &[Step], cx: &App) -> AnyElement {
    let has_run = steps.iter().any(|step| step.milliseconds.is_some());
    let rows: Vec<_> = steps.iter().map(|step| render_step(step, has_run, cx)).collect();
    let share = if has_run { tr!("Own time") } else { tr!("Own cost") };
    let head = h_flex()
        .h_7()
        .px_3()
        .gap_4()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().child(tr!("Step")))
        .child(cell(px(110.)).child(if has_run { tr!("Rows") } else { tr!("Expected rows") }))
        .children(has_run.then(|| cell(px(80.)).child(tr!("Time"))))
        .child(div().w(BAR_WIDTH + px(48.)).child(share));
    v_flex()
        .size_full()
        .child(head.border_b_1().border_color(cx.theme().border))
        .child(div().flex_1().min_h_0().overflow_y_scrollbar().children(rows))
        .into_any_element()
}

fn cell(width: Pixels) -> Div {
    div().w(width).flex_shrink_0().text_right()
}

fn render_step(step: &Step, has_run: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let is_slow = step.share >= SLOW_SHARE;
    let color = if is_slow { theme::number() } else { muted };
    let count = |rows: Option<f64>| rows.map(|rows| group_thousands(rows.round() as u64));
    let rows = if has_run {
        // What the server expected is worth reading only where it was far off.
        let actual = count(step.actual_rows).unwrap_or_else(|| tr!("Not run"));
        match (step.actual_rows, step.estimated_rows) {
            (Some(rows), Some(expected)) if is_far_off(rows, expected) => {
                tr!("%{actual} of %{expected}", actual, expected = group_thousands(expected.round() as u64))
            }
            _ => actual,
        }
    } else {
        count(step.estimated_rows).unwrap_or_default()
    };
    let time =
        step.milliseconds.map(|time| tr!("%{time} ms", time = format!("{time:.1}"))).unwrap_or_default();
    let detail = (!step.detail.is_empty()).then(|| {
        div()
            .text_xs()
            .text_color(muted)
            .font_family(theme.mono_font_family.clone())
            .child(step.detail.clone())
    });
    let share = h_flex()
        .w(BAR_WIDTH + px(48.))
        .flex_shrink_0()
        .gap_2()
        .child(
            div()
                .w(BAR_WIDTH)
                .h(px(4.))
                .bg(theme.border)
                .child(div().h_full().bg(color).w(relative(step.share as f32))),
        )
        .child(div().text_color(color).child(format!("{:.0}%", step.share * 100.)));
    h_flex()
        .items_start()
        .px_3()
        .py_1p5()
        .gap_4()
        .text_xs()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .pl(INDENT * step.depth as f32)
                .child(div().text_sm().child(step.title.clone()))
                .children(detail),
        )
        .child(cell(px(110.)).child(rows))
        .children(has_run.then(|| cell(px(80.)).child(time)))
        .child(share)
}

/// The server chose its plan with a count that was at least ten times too high or too low.
fn is_far_off(actual: f64, expected: f64) -> bool {
    let (low, high) = (actual.min(expected).max(1.), actual.max(expected).max(1.));
    high / low >= 10.
}
