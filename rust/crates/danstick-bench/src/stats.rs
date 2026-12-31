//! A run turned into the numbers a sweep point reports, as JSON and as a table.

use serde_json::{json, Value};

use crate::common::{Config, Mode, PadRun, Point, Run};

/// How far ahead an arrival is looked for before it is called out of order.
const WINDOW: usize = 64;

#[derive(Debug, Default)]
struct Presses {
    sent: u64,
    seen: u64,
    lost: u64,
    out_of_order: u64,
    /// Milliseconds from a transition written to the pad to the clone taking it.
    to_clone: Vec<f64>,
    /// The same, to the consumer reading it.
    to_reader: Vec<f64>,
}

/// Walk what arrived against what was sent, in order, counting what is missing or misplaced.
fn match_presses(pad: &PadRun, from_ns: u64, until_ns: u64, into: &mut Presses) {
    into.sent += pad.sent.len() as u64;
    into.seen += pad.seen.len() as u64;
    let mut next = 0;
    for seen in &pad.seen {
        let ahead = pad.sent[next..]
            .iter()
            .take(WINDOW)
            .position(|sent| sent.code == seen.code && sent.value == seen.value);
        let Some(skipped) = ahead else {
            into.out_of_order += 1;
            continue;
        };
        into.lost += skipped as u64;
        let sent = pad.sent[next + skipped];
        next += skipped + 1;
        if sent.at_ns >= from_ns && sent.at_ns <= until_ns {
            into.to_clone
                .push(seen.stamp_ns.saturating_sub(sent.at_ns) as f64 / 1e6);
            into.to_reader
                .push(seen.read_ns.saturating_sub(sent.at_ns) as f64 / 1e6);
        }
    }
    into.lost += (pad.sent.len() - next) as u64;
}

fn percentile(sorted: &[f64], fraction: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let at = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    Some(sorted[at])
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
}

fn latency(samples: &mut [f64]) -> Value {
    samples.sort_by(f64::total_cmp);
    let at = |fraction| percentile(samples, fraction).map(|ms| round(ms, 3));
    json!({
        "n": samples.len(),
        "p50": at(0.50),
        "p95": at(0.95),
        "p99": at(0.99),
        "max": at(1.0),
    })
}

fn ratio(top: u64, bottom: u64) -> Option<f64> {
    (bottom > 0).then(|| round(top as f64 / bottom as f64, 3))
}

fn base(point: Point, config: &Config) -> Value {
    json!({
        "mode": match config.mode { Mode::Fake => "fake", Mode::Uinput => "uinput" },
        "tier": config.tier,
        "pads": point.pads,
        "rate_hz": point.rate_hz,
        "streams": point.streams.name(),
        "consumer": point.consumer.name(),
        "duration_s": config.duration.as_secs_f64(),
        "press_hz": config.press_hz,
        "layout": if config.xbox { "xbox360" } else { "source" },
    })
}

/// A point that did not run, and why.
pub fn skipped(point: Point, config: &Config, why: &str) -> Value {
    let mut record = base(point, config);
    record["skipped"] = json!(why);
    record
}

/// One sweep point's record.
pub fn record(point: Point, config: &Config, run: &Run) -> Value {
    let (before, after) = (run.before, run.after);
    let wall_ns = after.wall_ns.saturating_sub(before.wall_ns).max(1);
    let wall_s = wall_ns as f64 / 1e9;
    let pads = point.pads.max(1) as f64;
    let mut presses = Presses::default();
    for pad in &run.pads {
        match_presses(pad, before.wall_ns, after.wall_ns, &mut presses);
    }
    let events = after.events - before.events;
    let reports = after.reports - before.reports;
    let allocs = after.allocs - before.allocs;
    let rw = after.daemon_rw - before.daemon_rw;
    let waits = after.waits - before.waits;
    let share = |ns: u64| round(ns as f64 / wall_ns as f64 / pads * 100.0, 3);
    let sum = |field: fn(&PadRun) -> u64| run.pads.iter().map(field).sum::<u64>();

    let mut record = base(point, config);
    let fields = json!({
        "reports_per_s_per_pad": round(reports as f64 / wall_s / pads, 1),
        "events_per_s": round(events as f64 / wall_s, 1),
        "frames_per_s": round((after.frames - before.frames) as f64 / wall_s, 1),
        "wakes_per_s": round(waits as f64 / wall_s, 1),
        "transitions_sent": presses.sent,
        "transitions_seen": presses.seen,
        "lost": presses.lost,
        "order_violations": presses.out_of_order,
        "latency_ms": latency(&mut presses.to_clone),
        "reader_latency_ms": latency(&mut presses.to_reader),
        "cpu_pct_per_pad_process": share(after.process_cpu_ns - before.process_cpu_ns),
        "cpu_pct_per_pad_daemon": share(after.daemon_cpu_ns - before.daemon_cpu_ns),
        "allocs_per_event": ratio(allocs, events),
        "allocs_per_report": ratio(allocs, reports),
        "allocs_per_report_beyond_wakes": ratio(allocs.saturating_sub(waits), reports),
        "alloc_bytes_per_event": ratio(after.alloc_bytes - before.alloc_bytes, events),
        "rw_syscalls_per_event": ratio(rw, events),
        "syscalls_per_event": ratio(rw + waits, events),
        "rw_syscalls_per_report": ratio(rw, reports),
        "syscalls_per_report": ratio(rw + waits, reports),
        "wakes_per_report": ratio(waits, reports),
        "clone_frames_per_s_per_pad": round(sum(|pad| pad.clone_frames) as f64 / wall_s / pads, 1),
        "flood": {
            "positions_replaced": sum(|pad| pad.flood.positions_replaced),
            "positions_stale": sum(|pad| pad.flood.positions_stale),
            "motion_summed": sum(|pad| pad.flood.motion_summed),
            "output_replaced": sum(|pad| pad.flood.output_replaced),
            "clone_dropped": sum(|pad| pad.flood.clone_dropped),
        },
        "clone_dropped_frames": sum(|pad| pad.clone_dropped),
        "fake_ring_dropped_reports": sum(|pad| pad.ring_dropped_reports),
        "fake_ring_lost_presses": sum(|pad| pad.ring_lost),
        "fake_desync_events": sum(|pad| pad.unexpected_events),
        "cgroup_throttled_ms": round(
            after.throttled_us.saturating_sub(before.throttled_us) as f64 / 1e3,
            1,
        ),
    });
    merge(&mut record, fields);

    if point.streams.sticks() {
        let settled = run
            .pads
            .iter()
            .all(|pad| match (pad.last_position, pad.expected_position) {
                (Some(last), Some(expected)) => (last - expected).abs() <= expected.abs() / 100,
                _ => false,
            });
        record["positions"] = json!({
            "updates_per_s_per_pad":
                round(sum(|pad| pad.position_updates) as f64 / wall_s / pads, 1),
            "frames_per_s_per_pad":
                round(sum(|pad| pad.position_frames) as f64 / wall_s / pads, 1),
            "final_matches": settled,
        });
    }
    let motions: Vec<_> = run.pads.iter().filter_map(|pad| pad.motion).collect();
    if !motions.is_empty() {
        let total =
            |field: fn(&crate::common::Motion) -> u64| motions.iter().map(field).sum::<u64>();
        let source: f64 = motions.iter().map(|m| m.source_degrees).sum();
        let client: f64 = motions.iter().map(|m| m.client_degrees).sum();
        let sent = total(|m| {
            if m.packets == 0 {
                0
            } else {
                u64::from(m.last_counter.wrapping_sub(m.first_counter)) + 1
            }
        });
        let samples = total(|m| m.source_samples);
        record["motion"] = json!({
            "slots": motions.len(),
            "source_samples": samples,
            "packets_sent": sent,
            "packets_heard": total(|m| m.packets),
            "samples_not_sent": samples as i64 - sent as i64,
            "packets_not_heard": sent as i64 - total(|m| m.packets) as i64,
            "source_degrees": round(source, 1),
            "client_degrees": round(client, 1),
            "rotation_error_pct":
                (source != 0.0).then(|| round((client - source) / source * 100.0, 2)),
            "stamps_backwards": total(|m| m.backwards),
        });
    }
    let rumbles: Vec<_> = run.pads.iter().filter_map(|pad| pad.rumble).collect();
    if !rumbles.is_empty() {
        let per_second = |r: &crate::common::Rumbled| {
            let span = r.last_ns.saturating_sub(r.first_ns.unwrap_or(r.last_ns));
            if span == 0 {
                0.0
            } else {
                (r.writes - 1) as f64 / (span as f64 / 1e9)
            }
        };
        let most = rumbles.iter().map(per_second).fold(0.0, f64::max);
        let commanded =
            rumbles[0].commands as f64 / (rumbles[0].command_span_ns.max(1) as f64 / 1e9);
        let gap = rumbles.iter().filter_map(|r| r.min_gap_ns).min();
        record["rumble"] = json!({
            "commands_per_s_per_pad": round(commanded, 1),
            "writes_per_s_per_pad_max": round(most, 1),
            "min_gap_ms": gap.map(|ns| round(ns as f64 / 1e6, 2)),
            "ends_at_last_level": rumbles.iter().all(|r| r.last_written == r.last_command),
        });
    }
    if !run.notes.is_empty() {
        record["notes"] = json!(run.notes);
    }
    record
}

fn merge(into: &mut Value, from: Value) {
    if let (Some(into), Value::Object(from)) = (into.as_object_mut(), from) {
        into.extend(from);
    }
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => text.clone(),
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() => format!("{float:.2}"),
            _ => number.to_string(),
        },
        other => other.to_string(),
    }
}

/// What a row says beside its numbers: drops, sums and anything that voids it.
fn remarks(record: &Value) -> String {
    let mut said = Vec::new();
    let count = |name: &str| record[name].as_u64().unwrap_or(0);
    if count("fake_desync_events") > 0 {
        said.push("FAKE DESYNC: void".to_owned());
    }
    if count("fake_ring_dropped_reports") > 0 {
        said.push(format!(
            "ring dropped {}",
            count("fake_ring_dropped_reports")
        ));
    }
    let flood = |name: &str| record["flood"][name].as_u64().unwrap_or(0);
    if flood("positions_replaced") > 0 {
        said.push(format!(
            "positions replaced {} ({} stale)",
            flood("positions_replaced"),
            flood("positions_stale")
        ));
    }
    if flood("motion_summed") > 0 {
        said.push(format!("motion summed {}", flood("motion_summed")));
    }
    if flood("output_replaced") > 0 {
        said.push(format!("rumble replaced {}", flood("output_replaced")));
    }
    if count("clone_dropped_frames") > 0 {
        said.push(format!("clone refused {}", count("clone_dropped_frames")));
    }
    if let Some(motion) = record.get("motion") {
        said.push(format!(
            "dsu unsent {} unheard {} rot {}%",
            cell(&motion["samples_not_sent"]),
            cell(&motion["packets_not_heard"]),
            cell(&motion["rotation_error_pct"])
        ));
    }
    if let Some(rumble) = record.get("rumble") {
        said.push(format!(
            "rumble {}/s gap {} ms{}",
            cell(&rumble["writes_per_s_per_pad_max"]),
            cell(&rumble["min_gap_ms"]),
            if rumble["ends_at_last_level"] == json!(true) {
                ""
            } else {
                " LAST LEVEL MISSED"
            }
        ));
    }
    if record
        .get("positions")
        .is_some_and(|p| p["final_matches"] == json!(false))
    {
        said.push("FINAL STICK WRONG".to_owned());
    }
    said.join("; ")
}

/// The sweep as a markdown table, one row a point.
pub fn table(records: &[Value]) -> String {
    let mut out = String::from(
        "| pads | Hz | streams | consumer | p50 ms | p95 ms | p99 ms | max ms | lost | order \
         | cpu%/pad daemon | cpu%/pad process | alloc/event | alloc/report | syscall/event \
         | syscall/report | reports/s/pad | remarks |\n\
         |--:|--:|---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|---|\n",
    );
    for record in records {
        let lead = format!(
            "| {} | {} | {} | {} ",
            cell(&record["pads"]),
            cell(&record["rate_hz"]),
            cell(&record["streams"]),
            cell(&record["consumer"])
        );
        if let Some(why) = record.get("skipped") {
            out.push_str(&format!(
                "{lead}| - | - | - | - | - | - | - | - | - | - | - | - | - | skipped: {} |\n",
                cell(why)
            ));
            continue;
        }
        let latency = &record["latency_ms"];
        out.push_str(&format!(
            "{lead}| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            cell(&latency["p50"]),
            cell(&latency["p95"]),
            cell(&latency["p99"]),
            cell(&latency["max"]),
            cell(&record["lost"]),
            cell(&record["order_violations"]),
            cell(&record["cpu_pct_per_pad_daemon"]),
            cell(&record["cpu_pct_per_pad_process"]),
            cell(&record["allocs_per_event"]),
            cell(&record["allocs_per_report"]),
            cell(&record["syscalls_per_event"]),
            cell(&record["syscalls_per_report"]),
            cell(&record["reports_per_s_per_pad"]),
            remarks(record)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{Seen, Sent};

    fn sent(code: u16, value: i32, at_ns: u64) -> Sent {
        Sent { code, value, at_ns }
    }

    fn seen(code: u16, value: i32, stamp_ns: u64) -> Seen {
        Seen {
            code,
            value,
            stamp_ns,
            read_ns: stamp_ns + 1_000_000,
        }
    }

    fn matched(sent: Vec<Sent>, seen: Vec<Seen>) -> Presses {
        let pad = PadRun {
            sent,
            seen,
            ..PadRun::default()
        };
        let mut presses = Presses::default();
        match_presses(&pad, 0, u64::MAX, &mut presses);
        presses
    }

    #[test]
    fn every_transition_arriving_in_order_loses_nothing_and_is_timed() {
        let presses = matched(
            vec![sent(0x130, 1, 1_000_000), sent(0x130, 0, 2_000_000)],
            vec![seen(0x130, 1, 1_500_000), seen(0x130, 0, 2_250_000)],
        );
        assert_eq!((presses.lost, presses.out_of_order), (0, 0));
        assert_eq!(presses.to_clone, vec![0.5, 0.25]);
        assert_eq!(presses.to_reader, vec![1.5, 1.25]);
    }

    #[test]
    fn a_transition_that_never_arrives_is_lost_wherever_it_was() {
        let all = vec![
            sent(0x130, 1, 1),
            sent(0x130, 0, 2),
            sent(0x131, 1, 3),
            sent(0x131, 0, 4),
        ];
        let middle = matched(all.clone(), vec![seen(0x130, 1, 5), seen(0x131, 1, 6)]);
        assert_eq!((middle.lost, middle.out_of_order), (2, 0));
        let tail = matched(all, vec![seen(0x130, 1, 5)]);
        assert_eq!((tail.lost, tail.out_of_order), (3, 0));
    }

    #[test]
    fn an_arrival_behind_one_already_matched_is_out_of_order() {
        let presses = matched(
            vec![sent(0x130, 1, 1), sent(0x131, 1, 2)],
            vec![seen(0x131, 1, 3), seen(0x130, 1, 4)],
        );
        assert_eq!((presses.lost, presses.out_of_order), (1, 1));
    }

    #[test]
    fn only_transitions_written_inside_the_window_are_timed() {
        let pad = PadRun {
            sent: vec![sent(0x130, 1, 10), sent(0x130, 0, 100)],
            seen: vec![seen(0x130, 1, 20), seen(0x130, 0, 120)],
            ..PadRun::default()
        };
        let mut presses = Presses::default();
        match_presses(&pad, 50, 200, &mut presses);
        assert_eq!(presses.to_clone.len(), 1);
        assert_eq!(presses.lost, 0);
    }

    #[test]
    fn a_skipped_point_is_a_row_that_says_why() {
        let rows = table(&[json!({
            "pads": 1, "rate_hz": 125, "streams": "gyro", "consumer": "fast", "skipped": "no uinput"
        })]);
        assert!(rows.contains("skipped: no uinput"), "{rows}");
    }
}
