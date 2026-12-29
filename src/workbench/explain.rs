//! Reads the plan a server made for a query, as a list of steps with their depth.

use anyhow::{Context as _, Result};
use serde_json::Value;

use crate::db::Engine;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    pub depth: usize,
    /// Such as `Seq Scan on orders`.
    pub title: String,
    /// Conditions and what they threw away. Can be empty.
    pub detail: String,
    pub estimated_rows: Option<f64>,
    /// None when the statement did not run.
    pub actual_rows: Option<f64>,
    /// With the steps below it, over all its loops.
    pub milliseconds: Option<f64>,
    cost: Option<f64>,
    /// From 0 to 1: how much of the whole this step took by itself. Time when it ran, otherwise the estimated cost.
    pub share: f64,
}

/// Whether the plan only estimates or the statement really runs. The second follows the rules for what it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    Estimate,
    Run,
}

/// None for engines whose plans Swale cannot draw.
pub fn explain_statement(statement: &str, engine: Engine, measure: Measure) -> Option<String> {
    let prefix = match (engine, measure) {
        (Engine::Postgres, Measure::Estimate) => "EXPLAIN (FORMAT JSON)",
        (Engine::Postgres, Measure::Run) => "EXPLAIN (ANALYZE, FORMAT JSON)",
        (Engine::MySql, Measure::Estimate) => "EXPLAIN FORMAT=TREE",
        (Engine::MySql, Measure::Run) => "EXPLAIN ANALYZE FORMAT=TREE",
        _ => return None,
    };
    Some(format!("{prefix} {statement}"))
}

pub fn read_plan(answer: &str, engine: Engine) -> Result<Vec<Step>> {
    let mut steps = match engine {
        Engine::Postgres => read_postgres(answer)?,
        _ => read_tree(answer),
    };
    if steps.is_empty() {
        anyhow::bail!(said!("The server sent no plan"));
    }
    share_out(&mut steps);
    Ok(steps)
}

fn read_postgres(answer: &str) -> Result<Vec<Step>> {
    let answer: Value = serde_json::from_str(answer).context(said!("The plan could not be read"))?;
    let mut steps = Vec::new();
    push_postgres(&answer[0]["Plan"], 0, &mut steps);
    Ok(steps)
}

fn push_postgres(plan: &Value, depth: usize, steps: &mut Vec<Step>) {
    let text = |name: &str| plan[name].as_str();
    let Some(kind) = text("Node Type") else { return };
    let mut title = match text("Join Type") {
        Some(join) if join != "Inner" => format!("{kind}, {}", join.to_lowercase()),
        _ => kind.to_owned(),
    };
    if let Some(index) = text("Index Name") {
        title += &format!(" using {index}");
    }
    if let Some(relation) = text("Relation Name").or(text("CTE Name")).or(text("Function Name")) {
        title += &format!(" on {relation}");
    }
    if let Some(alias) = text("Alias").filter(|alias| Some(*alias) != text("Relation Name")) {
        title += &format!(" {alias}");
    }

    let loops = plan["Actual Loops"].as_f64();
    let over_all_loops = |name: &str| Some(plan[name].as_f64()? * loops?);
    let conditions = [
        "Index Cond",
        "Recheck Cond",
        "Hash Cond",
        "Merge Cond",
        "Join Filter",
        "Filter",
        "Sort Key",
        "Group Key",
    ];
    let mut details: Vec<String> = conditions
        .into_iter()
        .filter_map(|name| Some(format!("{name}: {}", list_text(&plan[name])?)))
        .collect();
    if let Some(removed) = over_all_loops("Rows Removed by Filter").filter(|removed| *removed > 0.) {
        details.push(tr!("%{removed} rows thrown away", removed = format!("{removed:.0}")));
    }
    if text("Sort Space Type") == Some("Disk") {
        details.push("Sorted on disk".into());
    }
    steps.push(Step {
        depth,
        title,
        detail: details.join(", "),
        estimated_rows: plan["Plan Rows"].as_f64(),
        actual_rows: over_all_loops("Actual Rows"),
        milliseconds: over_all_loops("Actual Total Time"),
        cost: plan["Total Cost"].as_f64(),
        share: 0.,
    });
    for child in plan["Plans"].as_array().into_iter().flatten() {
        push_postgres(child, depth + 1, steps);
    }
}

/// A condition is a text, a sort key a list of them.
fn list_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
        _ => None,
    }
}

/// `-> Filter: (a > 1)  (cost=2.5 rows=3) (actual time=0.05..0.06 rows=3 loops=1)`, indented by four.
fn read_tree(answer: &str) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    for line in answer.lines() {
        let Some(text) = line.trim_start().strip_prefix("-> ") else {
            // A condition can hold a line break.
            if let Some(step) = steps.last_mut().filter(|_| !line.trim().is_empty()) {
                step.detail = format!("{} {}", step.detail, line.trim()).trim().to_owned();
            }
            continue;
        };
        let depth = (line.len() - line.trim_start().len()) / 4;
        let numbers_start = ["  (cost=", "  (actual time=", "  (never executed)"]
            .iter()
            .filter_map(|start| text.find(start))
            .min()
            .unwrap_or(text.len());
        let (name, numbers) = text.split_at(numbers_start);
        let (estimate, actual) = numbers.split_once("(actual ").unwrap_or((numbers, ""));
        let (title, detail) = name.split_once(": ").unwrap_or((name, ""));
        let loops = number_after(actual, "loops=");
        let over_all_loops = |value: Option<f64>| Some(value? * loops?);
        steps.push(Step {
            depth,
            title: title.trim().to_owned(),
            detail: detail.trim().to_owned(),
            estimated_rows: number_after(estimate, "rows="),
            actual_rows: over_all_loops(number_after(actual, "rows=")),
            milliseconds: over_all_loops(number_after(actual, "..")),
            cost: number_after(estimate, "cost=").map(|first| number_after(estimate, "..").unwrap_or(first)),
            share: 0.,
        });
    }
    steps
}

fn number_after(text: &str, name: &str) -> Option<f64> {
    let rest = &text[text.find(name)? + name.len()..];
    let is_number =
        |character: char| character.is_ascii_digit() || matches!(character, '.' | 'e' | '+' | '-');
    let end = rest.find(|character| !is_number(character)).unwrap_or(rest.len());
    // `0.05..0.06` is two numbers.
    rest[..end].split("..").next()?.parse().ok()
}

/// What each step took without the ones below it.
/// shortcut: steps of parallel workers count the time of all workers, upgrade when plans with many look wrong.
fn share_out(steps: &mut [Step]) {
    let has_times = steps.iter().any(|step| step.milliseconds.is_some());
    let total = |step: &Step| if has_times { step.milliseconds } else { step.cost }.unwrap_or(0.);
    let own: Vec<f64> = (0..steps.len())
        .map(|index| {
            let depth = steps[index].depth;
            let below = steps[index + 1..].iter().take_while(|step| step.depth > depth);
            let children: f64 = below.filter(|step| step.depth == depth + 1).map(total).sum();
            (total(&steps[index]) - children).max(0.)
        })
        .collect();
    let whole: f64 = own.iter().sum();
    for (step, own) in steps.iter_mut().zip(own) {
        step.share = if whole > 0. { own / whole } else { 0. };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_postgres_plan_and_finds_the_slow_step() {
        let answer = r#"[{"Plan": {"Node Type": "Hash Join", "Join Type": "Left", "Total Cost": 50.0, "Plan Rows": 5,
            "Actual Total Time": 10.0, "Actual Rows": 4, "Actual Loops": 1, "Hash Cond": "(a.id = b.id)", "Plans": [
              {"Node Type": "Seq Scan", "Relation Name": "orders", "Alias": "o", "Total Cost": 40, "Plan Rows": 100,
               "Actual Total Time": 4.0, "Actual Rows": 3, "Actual Loops": 2, "Filter": "(x > 1)", "Rows Removed by Filter": 7},
              {"Node Type": "Index Scan", "Index Name": "b_pkey", "Relation Name": "b", "Alias": "b", "Total Cost": 5,
               "Plan Rows": 1, "Actual Total Time": 1.0, "Actual Rows": 1, "Actual Loops": 1}]}}]"#;
        let steps = read_plan(answer, Engine::Postgres).unwrap();
        let titles: Vec<&str> = steps.iter().map(|step| step.title.as_str()).collect();
        assert_eq!(titles, ["Hash Join, left", "Seq Scan on orders o", "Index Scan using b_pkey on b"]);
        assert_eq!(steps[1].detail, "Filter: (x > 1), 14 rows thrown away");
        assert_eq!((steps[1].actual_rows, steps[1].milliseconds), (Some(6.), Some(8.)));
        let shares: Vec<f64> = steps.iter().map(|step| (step.share * 100.).round()).collect();
        assert_eq!(shares, [10., 80., 10.]);
        assert!(read_plan("[]", Engine::Postgres).is_err());
    }

    #[test]
    fn reads_the_tree_of_mysql() {
        let answer = "-> Limit: 3 row(s)  (cost=9.5 rows=3) (actual time=0.05..2 rows=3 loops=1)\n    -> Nested loop inner join  (cost=9.5 rows=3) (actual time=0.05..2 rows=3 loops=1)\n        -> Table scan on u  (cost=1.5 rows=1e+6) (actual time=0.01..0.5 rows=3 loops=1)\n        -> Filter: (d.a = 'x..y')  (cost=0.25..0.5 rows=1) (never executed)\n";
        let steps = read_plan(answer, Engine::MySql).unwrap();
        assert_eq!(steps.iter().map(|step| step.depth).collect::<Vec<_>>(), [0, 1, 2, 2]);
        assert_eq!((steps[0].title.as_str(), steps[0].detail.as_str()), ("Limit", "3 row(s)"));
        assert_eq!((steps[2].estimated_rows, steps[2].actual_rows), (Some(1e6), Some(3.)));
        assert_eq!((steps[3].detail.as_str(), steps[3].milliseconds), ("(d.a = 'x..y')", None));
        assert_eq!(steps[3].cost, Some(0.5));
        assert_eq!((steps[1].share * 100.).round(), 75.);
    }
}
