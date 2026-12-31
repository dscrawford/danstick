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

fn judge(budgets: &Value, record: &Value, timed: bool, said: &mut Vec<String>) {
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
    let budget = entries(budgets).iter().find(|entry| {
        ["pads", "rate_hz", "streams"]
            .iter()
            .all(|axis| entry[axis] == record[axis])
    });
    let Some(budget) = budget else {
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
    if let Some(limit) = budget["p99_ms_below"].as_f64().filter(|_| timed) {
        match record["latency_ms"]["p99"].as_f64() {
            Some(p99) if p99 < limit => {}
            Some(p99) => said.push(format!(
                "p99 press latency {p99} ms is not under {limit} ms"
            )),
            None => said.push("no p99 press latency".to_owned()),
        }
    }
}

/// Everything wrong with these records, a line each; empty when the sweep is inside its budgets.
/// Latency limits are judged only when `timed`: an unoptimized build is too slow to hold to one.
pub fn failures(budgets: &Value, records: &[Value], timed: bool) -> Vec<String> {
    let mut out = Vec::new();
    for record in records {
        let mut said = Vec::new();
        judge(budgets, record, timed, &mut said);
        let name = format!(
            "{} pads {} Hz {} {}",
            record["pads"],
            record["rate_hz"],
            record["streams"].as_str().unwrap_or("?"),
            record["consumer"].as_str().unwrap_or("?"),
        );
        out.extend(said.into_iter().map(|what| format!("{name}: {what}")));
    }
    if records.is_empty() {
        out.push("no point ran".to_owned());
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
