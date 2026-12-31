//! Whether a sweep's records stay inside the checked-in budgets.

use serde_json::Value;

/// The sweep a budget file covers: every pad count, rate and stream it has an entry for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Axes {
    pub pads: Vec<usize>,
    pub rates: Vec<u32>,
    pub streams: Vec<String>,
    pub consumers: Vec<String>,
}

fn distinct<T: PartialEq>(values: impl Iterator<Item = T>) -> Vec<T> {
    let mut out = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn entries(budgets: &Value) -> &[Value] {
    budgets["points"].as_array().map_or(&[], Vec::as_slice)
}

/// The axes a budget file asks to be swept, or what is wrong with the file.
pub fn axes(budgets: &Value) -> Result<Axes, String> {
    let points = entries(budgets);
    let number = |name: &'static str| {
        points
            .iter()
            .map(move |point| {
                point[name]
                    .as_u64()
                    .ok_or_else(|| format!("a point has no number for {name:?}: {point}"))
            })
            .collect::<Result<Vec<u64>, String>>()
    };
    let text = |values: Option<&Vec<Value>>, name: &str| {
        values
            .into_iter()
            .flatten()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<String>>>()
            .filter(|names| !names.is_empty())
            .ok_or_else(|| format!("no {name} named"))
    };
    let streams: Option<Vec<Value>> = points
        .iter()
        .map(|point| point.get("streams").cloned())
        .collect();
    let axes = Axes {
        pads: distinct(number("pads")?.into_iter().map(|pads| pads as usize)),
        rates: distinct(number("rate_hz")?.into_iter().map(|rate| rate as u32)),
        streams: distinct(text(streams.as_ref(), "streams")?.into_iter()),
        consumers: text(budgets["consumers"].as_array(), "consumers")?,
    };
    if axes.pads.is_empty() {
        return Err("no points budgeted".to_owned());
    }
    Ok(axes)
}

fn budget_of<'a>(budgets: &'a Value, record: &Value) -> Option<&'a Value> {
    entries(budgets).iter().find(|entry| {
        ["pads", "rate_hz", "streams"]
            .iter()
            .all(|axis| entry[axis] == record[axis])
    })
}

/// How many times a point over its latency limit is run before the sweep moves on.
pub const ATTEMPTS: u32 = 3;

/// How one run of a point stands against its latency limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Under the limit, or the point has none.
    Inside,
    /// Over it in a window the kernel throttled this cgroup in, which says nothing of danstick.
    Stalled,
    /// Over it with nothing else to blame.
    Over,
}

pub fn pace(budgets: &Value, record: &Value) -> Pace {
    let limit = budget_of(budgets, record).and_then(|budget| budget["p99_ms_below"].as_f64());
    match (limit, record["latency_ms"]["p99"].as_f64()) {
        (Some(limit), Some(p99)) if p99 >= limit => {
            if record["cgroup_throttled_ms"].as_f64().unwrap_or(0.0) > 0.0 {
                Pace::Stalled
            } else {
                Pace::Over
            }
        }
        _ => Pace::Inside,
    }
}

fn judge(budgets: &Value, record: &Value, said: &mut Vec<String>) {
    if let Some(why) = record.get("skipped") {
        said.push(format!("did not run: {why}"));
        return;
    }
    for (field, what) in [
        ("lost", "transitions lost"),
        ("order_violations", "transitions out of order"),
        (
            "fake_desync_events",
            "events the pads never sent, so the row is void",
        ),
    ] {
        match record[field].as_u64() {
            Some(0) => {}
            Some(count) => said.push(format!("{count} {what}")),
            None => said.push(format!("no {field} in the record")),
        }
    }
    if record["latency_ms"]["n"].as_u64().unwrap_or(0) == 0 {
        said.push("no press was timed".to_owned());
    }
    let Some(budget) = budget_of(budgets, record) else {
        said.push("no budget for this point".to_owned());
        return;
    };
    for (field, limit) in budget["max"].as_object().into_iter().flatten() {
        match (record[field].as_f64(), limit.as_f64()) {
            (Some(value), Some(limit)) if value <= limit => {}
            (Some(value), Some(limit)) => {
                said.push(format!("{field} {value} is over its budget of {limit}"));
            }
            _ => said.push(format!(
                "{field} is not a number in the record or the budget"
            )),
        }
    }
}

/// What a checked sweep came to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Everything outside its budget, a line each.
    pub failures: Vec<String>,
    /// Latency limits no run could be held to, a line each.
    pub unjudged: Vec<String>,
}

fn point_of(record: &Value) -> [&Value; 4] {
    ["pads", "rate_hz", "streams", "consumer"].map(|axis| &record[axis])
}

/// Judge a sweep's records, where a point run again follows its earlier runs. Losses and counts
/// are held to in every run; a latency limit is met by any run under it, and only when `timed`.
pub fn verdict(budgets: &Value, records: &[Value], timed: bool) -> Verdict {
    let mut out = Verdict::default();
    for runs in records.chunk_by(|a, b| point_of(a) == point_of(b)) {
        let [pads, rate, streams, consumer] = point_of(&runs[0]);
        let name = format!(
            "{pads} pads {rate} Hz {} {}",
            streams.as_str().unwrap_or("?"),
            consumer.as_str().unwrap_or("?"),
        );
        let mut said = Vec::new();
        for run in runs {
            judge(budgets, run, &mut said);
        }
        out.failures
            .extend(said.into_iter().map(|what| format!("{name}: {what}")));
        let paces: Vec<Pace> = runs.iter().map(|run| pace(budgets, run)).collect();
        if !timed || paces.contains(&Pace::Inside) {
            continue;
        }
        let p99s: Vec<String> = runs
            .iter()
            .map(|run| run["latency_ms"]["p99"].to_string())
            .collect();
        let p99s = p99s.join(", ");
        if paces.contains(&Pace::Over) {
            out.failures.push(format!(
                "{name}: p99 press latency was {p99s} ms, never under its limit"
            ));
        } else {
            out.unjudged.push(format!(
                "{name}: p99 press latency was {p99s} ms, each time with this cgroup throttled"
            ));
        }
    }
    if records.is_empty() {
        out.failures.push("no point ran".to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn budgets() -> Value {
        json!({
            "consumers": ["fast", "stalled"],
            "points": [
                {"pads": 4, "rate_hz": 1000, "streams": "buttons",
                 "max": {"allocs_per_report": 1.0}},
                {"pads": 16, "rate_hz": 1000, "streams": "all",
                 "max": {"allocs_per_report": 20.0}, "p99_ms_below": 16.7},
            ],
        })
    }

    fn failures(budgets: &Value, records: &[Value], timed: bool) -> Vec<String> {
        verdict(budgets, records, timed).failures
    }

    fn record(pads: u64, streams: &str) -> Value {
        json!({
            "pads": pads, "rate_hz": 1000, "streams": streams, "consumer": "fast",
            "lost": 0, "order_violations": 0, "fake_desync_events": 0,
            "latency_ms": {"n": 300, "p99": 2.5},
            "allocs_per_report": 0.9,
        })
    }

    #[test]
    fn the_axes_are_the_budgeted_points() {
        let axes = axes(&budgets()).expect("axes");
        assert_eq!(axes.pads, [4, 16]);
        assert_eq!(axes.rates, [1000]);
        assert_eq!(axes.streams, ["buttons", "all"]);
        assert_eq!(axes.consumers, ["fast", "stalled"]);
    }

    #[test]
    fn a_file_with_no_points_is_refused() {
        assert!(axes(&json!({"consumers": ["fast"], "points": []})).is_err());
        assert!(axes(&json!({"points": [{"pads": 1, "rate_hz": 1, "streams": "all"}]})).is_err());
    }

    #[test]
    fn a_record_inside_its_budget_passes() {
        assert_eq!(failures(&budgets(), &[record(4, "buttons")], true), [""; 0]);
    }

    #[test]
    fn a_lost_or_misplaced_press_fails() {
        for field in ["lost", "order_violations", "fake_desync_events"] {
            let mut record = record(4, "buttons");
            record[field] = json!(1);
            assert_eq!(failures(&budgets(), &[record], true).len(), 1, "{field}");
        }
    }

    #[test]
    fn a_count_over_its_budget_fails_and_one_at_it_passes() {
        let mut record = record(4, "buttons");
        record["allocs_per_report"] = json!(1.0);
        assert!(failures(&budgets(), std::slice::from_ref(&record), true).is_empty());
        record["allocs_per_report"] = json!(1.001);
        let said = failures(&budgets(), &[record], true);
        assert_eq!(said.len(), 1);
        assert!(
            said[0].contains("allocs_per_report 1.001 is over its budget of 1"),
            "{said:?}"
        );
    }

    #[test]
    fn a_p99_at_a_frame_fails_only_where_it_is_budgeted() {
        let mut slow = record(16, "all");
        slow["latency_ms"]["p99"] = json!(16.7);
        assert_eq!(
            failures(&budgets(), std::slice::from_ref(&slow), true).len(),
            1
        );
        assert!(failures(&budgets(), &[slow], false).is_empty());
        let mut unbudgeted = record(4, "buttons");
        unbudgeted["latency_ms"]["p99"] = json!(40.0);
        assert!(failures(&budgets(), &[unbudgeted], true).is_empty());
    }

    fn slow(p99: f64, throttled_ms: f64) -> Value {
        let mut slow = record(16, "all");
        slow["latency_ms"]["p99"] = json!(p99);
        slow["cgroup_throttled_ms"] = json!(throttled_ms);
        slow
    }

    #[test]
    fn a_slow_run_is_forgiven_by_a_run_under_the_limit() {
        let runs = [slow(20.0, 0.0), slow(30.0, 0.0), record(16, "all")];
        assert_eq!(verdict(&budgets(), &runs, true), Verdict::default());
        assert_eq!(failures(&budgets(), &runs[..2], true).len(), 1);
    }

    #[test]
    fn a_run_slow_while_throttled_is_unjudged_unless_another_was_slow_unthrottled() {
        assert_eq!(pace(&budgets(), &slow(20.0, 35.5)), Pace::Stalled);
        assert_eq!(pace(&budgets(), &slow(20.0, 0.0)), Pace::Over);
        assert_eq!(pace(&budgets(), &slow(2.0, 35.5)), Pace::Inside);
        let stalled = verdict(&budgets(), &[slow(20.0, 35.5), slow(18.0, 1.0)], true);
        assert_eq!((stalled.failures.len(), stalled.unjudged.len()), (0, 1));
        let mixed = verdict(&budgets(), &[slow(20.0, 35.5), slow(18.0, 0.0)], true);
        assert_eq!((mixed.failures.len(), mixed.unjudged.len()), (1, 0));
    }

    #[test]
    fn a_count_over_its_budget_in_any_run_fails() {
        let mut dear = record(16, "all");
        dear["allocs_per_report"] = json!(21.0);
        assert_eq!(
            failures(&budgets(), &[dear, record(16, "all")], true).len(),
            1
        );
    }

    #[test]
    fn a_point_that_did_not_run_or_has_no_budget_fails() {
        let mut skipped = record(4, "buttons");
        skipped["skipped"] = json!("no ptys");
        assert_eq!(failures(&budgets(), &[skipped], true).len(), 1);
        assert_eq!(failures(&budgets(), &[record(8, "buttons")], true).len(), 1);
        assert_eq!(failures(&budgets(), &[], true).len(), 1);
        let mut untimed = record(4, "buttons");
        untimed["latency_ms"]["n"] = json!(0);
        assert_eq!(failures(&budgets(), &[untimed], true).len(), 1);
    }
}
