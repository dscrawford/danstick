//! danstick-bench: load danstick's hot paths and write down what it cost.

use std::io::Write;
use std::time::{Duration, Instant};

use danstick_bench::common::{Config, Consumer, Mode, Point, Streams};
use danstick_bench::{alloc, check, fake, stats, uinput};

#[global_allocator]
static GLOBAL: alloc::Counting = alloc::Counting;

const USAGE: &str = "\
danstick-bench [--tier fast|full] [--mode fake|uinput] [options]

  --tier fast|full        the sweep to run (default fast)
  --mode fake|uinput      in process (default), or through real uinput devices
  --pads 1,4,8,16,32      pads seated at once
  --rates 125,1000,8000   reports a second from each pad
  --streams buttons,sticks,gyro,rumble,all
  --consumers fast,slow,stalled
  --duration-ms N         measured window of each point (default 1500)
  --warmup-ms N           run before the window opens (default 300)
  --press-hz N            button transitions a second on each pad (default 100)
  --gyro-hz N             motion samples a second (default 1000)
  --rumble-hz N           rumble levels a second from the game (default 60)
  --slow-ms N             a slow consumer's sleep between reads (default 17)
  --stall-ms N            a stalled consumer's stop, once a second (default 200)
  --layout xbox360|source what the clone wears (default xbox360)
  --ring N                reports a fake hidraw node holds unread (default 16)
  --max-seconds N         stop starting new points after this long
  --jsonl PATH            append one JSON line a point (default stdout)
  --md PATH               write the table there when the sweep ends
  --table PATH            only turn an existing JSONL file into the table
  --check PATH            sweep the points budgeted in that file and fail on any outside it

Every option is also read from DANSTICK_BENCH_<NAME>, e.g. DANSTICK_BENCH_PADS=1,4.

The syscall columns count read- and write-family calls and epoll_wait only. For every call
(sendto, recvfrom, ioctl, futex) run one point under `strace -f -ff -qq -o DIR/t` and count the
files of the threads named `bench loop` and `pad out`; latency under strace means nothing.";

/// An option's value: the command line's, else the environment's.
fn option(args: &[String], name: &str) -> Option<String> {
    let flag = format!("--{name}");
    let given = args
        .iter()
        .position(|arg| *arg == flag)
        .and_then(|at| args.get(at + 1).cloned());
    given.or_else(|| {
        let variable = format!("DANSTICK_BENCH_{}", name.replace('-', "_").to_uppercase());
        std::env::var(variable)
            .ok()
            .filter(|value| !value.is_empty())
    })
}

fn list<T>(
    args: &[String],
    name: &str,
    parse: impl Fn(&str) -> Option<T>,
    default: Vec<T>,
) -> Result<Vec<T>, String> {
    let Some(given) = option(args, name) else {
        return Ok(default);
    };
    given
        .split(',')
        .map(|item| parse(item.trim()).ok_or_else(|| format!("--{name}: {item:?} is not one")))
        .collect()
}

fn number(args: &[String], name: &str, default: u64) -> Result<u64, String> {
    match option(args, name) {
        Some(given) => given
            .parse()
            .map_err(|_| format!("--{name}: {given:?} is not a number")),
        None => Ok(default),
    }
}

fn write_table(jsonl: &str, to: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(jsonl).map_err(|error| format!("{jsonl}: {error}"))?;
    let records: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    std::fs::write(to, stats::table(&records)).map_err(|error| format!("{to}: {error}"))
}

/// A budget file, and the sweep it covers.
fn budgeted(path: &str) -> Result<(serde_json::Value, check::Axes), String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    let budgets = serde_json::from_str(&text).map_err(|error| format!("{path}: {error}"))?;
    let axes = check::axes(&budgets).map_err(|error| format!("{path}: {error}"))?;
    Ok((budgets, axes))
}

/// Run the sweep the arguments ask for; false when it was checked and is outside its budgets.
fn sweep(args: &[String]) -> Result<bool, String> {
    let md = option(args, "md");
    if let Some(existing) = option(args, "table") {
        let to = md.ok_or("--table needs --md PATH to write to")?;
        return write_table(&existing, &to).map(|()| true);
    }
    let budgets = option(args, "check")
        .map(|path| budgeted(&path))
        .transpose()?;
    let full = match option(args, "tier").as_deref() {
        None | Some("fast") => false,
        Some("full") => true,
        Some(other) => return Err(format!("--tier: {other:?} is neither fast nor full")),
    };
    let mode = match option(args, "mode").as_deref() {
        None | Some("fake") => Mode::Fake,
        Some("uinput") => Mode::Uinput,
        Some(other) => return Err(format!("--mode: {other:?} is neither fake nor uinput")),
    };
    let xbox = match option(args, "layout").as_deref() {
        None | Some("xbox360") => true,
        Some("source") => false,
        Some(other) => return Err(format!("--layout: {other:?} is not a layout")),
    };
    let count = |text: &str| text.parse::<usize>().ok().filter(|count| *count > 0);
    let rate = |text: &str| text.parse::<u32>().ok().filter(|rate| *rate > 0);
    let named = |names: &[String], what: &str| format!("--check: {names:?} is not all {what}");
    let (pads, rates, every_stream, consumers) = if let Some((_, axes)) = budgets.as_ref() {
        let streams: Option<Vec<Streams>> = axes
            .streams
            .iter()
            .map(|name| Streams::parse(name))
            .collect();
        let consumers: Option<Vec<Consumer>> = axes
            .consumers
            .iter()
            .map(|name| Consumer::parse(name))
            .collect();
        (
            axes.pads.clone(),
            axes.rates.clone(),
            streams.ok_or_else(|| named(&axes.streams, "streams"))?,
            consumers.ok_or_else(|| named(&axes.consumers, "consumers"))?,
        )
    } else if full {
        (
            vec![1, 4, 8, 16, 32],
            vec![125, 1000, 8000],
            Streams::EVERY.to_vec(),
            Consumer::EVERY.to_vec(),
        )
    } else {
        (
            vec![1, 4],
            vec![1000],
            Streams::EVERY.to_vec(),
            vec![Consumer::Fast, Consumer::Stalled],
        )
    };
    let pads = list(args, "pads", count, pads)?;
    let rates = list(args, "rates", rate, rates)?;
    let streams = list(args, "streams", Streams::parse, every_stream)?;
    let consumers = list(args, "consumers", Consumer::parse, consumers)?;
    let config = Config {
        mode,
        tier: if full { "full" } else { "fast" },
        duration: Duration::from_millis(number(args, "duration-ms", 1500)?),
        warmup: Duration::from_millis(number(args, "warmup-ms", 300)?),
        press_hz: number(args, "press-hz", 100)? as u32,
        gyro_hz: number(args, "gyro-hz", 1000)? as u32,
        rumble_hz: number(args, "rumble-hz", 60)? as u32,
        slow: Duration::from_millis(number(args, "slow-ms", 17)?),
        stall: Duration::from_millis(number(args, "stall-ms", 200)?),
        xbox,
        ring: number(args, "ring", 16)? as usize,
    };
    let budget = option(args, "max-seconds")
        .map(|given| {
            given
                .parse::<u64>()
                .map_err(|_| "--max-seconds: not a number")
        })
        .transpose()?
        .map(Duration::from_secs);
    let mut jsonl: Box<dyn Write> = match option(args, "jsonl") {
        Some(path) => Box::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|error| format!("{path}: {error}"))?,
        ),
        None => Box::new(std::io::stdout()),
    };
    let uinput = mode == Mode::Fake || uinput::available();

    let mut points = Vec::new();
    for &pads in &pads {
        for &rate_hz in &rates {
            for &streams in &streams {
                for &consumer in &consumers {
                    points.push(Point {
                        pads,
                        rate_hz,
                        streams,
                        consumer,
                    });
                }
            }
        }
    }
    // An unoptimized loop falls behind 16 pads at 1 kHz, so only its counts are judged.
    let timed = !cfg!(debug_assertions);
    let started = Instant::now();
    let mut records = Vec::new();
    let mut index = 0;
    let mut attempt = 1;
    while let Some(point) = points.get(index).copied() {
        let mut record = if budget.is_some_and(|budget| started.elapsed() > budget) {
            stats::skipped(point, &config, "the sweep's time budget ran out")
        } else if !uinput {
            stats::skipped(point, &config, "/dev/uinput is not writable here")
        } else if let Some(why) = (mode == Mode::Uinput)
            .then(|| uinput::unsupported(point))
            .flatten()
        {
            stats::skipped(point, &config, why)
        } else {
            let run = match mode {
                Mode::Fake => fake::run(point, &config),
                Mode::Uinput => uinput::run(point, &config),
            };
            match run {
                Ok(run) => stats::record(point, &config, &run),
                Err(error) => stats::skipped(point, &config, &format!("failed: {error}")),
            }
        };
        eprintln!(
            "[{}/{}] {} pads {} Hz {} {}: p99 {} ms, lost {}{}",
            index + 1,
            points.len(),
            point.pads,
            point.rate_hz,
            point.streams.name(),
            point.consumer.name(),
            record["latency_ms"]["p99"],
            record["lost"],
            record
                .get("skipped")
                .map(|why| format!(" (skipped: {why})"))
                .unwrap_or_default()
        );
        // A point over its latency limit is run again: one stalled window is the box, three are not.
        let again = budgets.as_ref().is_some_and(|(budgets, _)| {
            timed
                && attempt < check::ATTEMPTS
                && check::pace(budgets, &record) != check::Pace::Inside
        });
        if budgets.is_some() {
            record["attempt"] = attempt.into();
        }
        writeln!(jsonl, "{record}").map_err(|error| error.to_string())?;
        let _ = jsonl.flush();
        records.push(record);
        if again {
            attempt += 1;
        } else {
            index += 1;
            attempt = 1;
        }
    }
    if let Some(to) = md {
        std::fs::write(&to, stats::table(&records)).map_err(|error| format!("{to}: {error}"))?;
    }
    let Some((budgets, _)) = budgets else {
        return Ok(true);
    };
    if !timed {
        eprintln!("check: an unoptimized build, so latency is not judged; counts and losses are");
    }
    let verdict = check::verdict(&budgets, &records, timed);
    for unjudged in &verdict.unjudged {
        eprintln!("check: NOT JUDGED {unjudged}");
    }
    for failure in &verdict.failures {
        eprintln!("check: FAILED {failure}");
    }
    eprintln!(
        "check: {} points in {} runs, {} outside the budgets, {} latency limits not judged",
        points.len(),
        records.len(),
        verdict.failures.len(),
        verdict.unjudged.len()
    );
    Ok(verdict.failures.is_empty())
}

fn main() -> std::process::ExitCode {
    alloc::mark_harness();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return std::process::ExitCode::SUCCESS;
    }
    match sweep(&args) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(error) => {
            eprintln!("danstick-bench: {error}\n\n{USAGE}");
            std::process::ExitCode::FAILURE
        }
    }
}
