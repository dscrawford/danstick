# Benchmarks

`rust/crates/danstick-bench` loads danstick's hot paths and writes down what they cost. It is a
workspace member outside the default members: a plain `cargo build`, `test` or `clippy` skips it,
and the flake's package never compiles it. Name it with `-p danstick-bench` (or `--workspace`).

## The harness

    cd rust && cargo build --release -p danstick-bench
    target/release/danstick-bench --help
    target/release/danstick-bench                                   # fast tier: 20 points, ~45 s
    target/release/danstick-bench --pads 4 --rates 1000 --streams all --consumers stalled
    target/release/danstick-bench --table out.jsonl --md out.md     # a table from old records

One JSON line a point on stdout, or appended to `--jsonl PATH`; `--md PATH` writes the table.
Fake mode (the default) needs no `/dev/uinput`: a pty stands in for each pad's hidraw node and a
pipe for each clone, with the real `triton::Source`, `Reactor`, `Republisher` and DSU server
between them. The loop arms the reactor's flush timer from `Republisher::flush_positions` as
`Server::run` does, so positions leave through the one-slot mailbox and its 10 ms gap, and motion
through the sum (`docs/EVENTS.md`, "What a flood cost"). The pad is a Triton, so rumble goes
through `rumble_out`; an evdev pad's `ff_out` writer is reached in uinput mode only. A point is pads x reports a second x stream x consumer, and a press is tapped in
every stream, so each row is press latency while that stream floods.

What a record says of a flood: `flood` is the seats' own counters summed over the pads for the
whole run (`positions_replaced`, `positions_stale`, `motion_summed`, `output_replaced`,
`clone_dropped`); `clone_frames_per_s_per_pad` is frames a clone's reader saw in the window and
`positions.frames_per_s_per_pad` those of them that moved an axis. A press takes the sticks'
newest positions with it, so with `--press-hz 100` a pad's clone sees up to 100 position frames
a second from presses and up to 100 more from the gap.

The fake node never holds more than 48 reports the source has not read: N_TTY hands a reader
4095 bytes at once, and a 64-byte report split there leaves every later read a byte out of step
until the node runs dry. A report over that bound is refused as a full ring refuses it.

## The fast tier: the stress check

    cd rust && cargo test --release -p danstick-bench
    target/release/danstick-bench --check crates/danstick-bench/budgets.json

`tests/stress.rs` runs the second line with the binary cargo built. It sweeps the 30 points
budgeted in `budgets.json` (1, 4 and 16 pads at 1 kHz, every stream, a fast and a stalled
consumer; about a minute), exits 1 if any point is outside its budget and names each one on
stderr. CI's `bench` job runs it on every pull request and uploads the records as `bench-stress`.

A point fails when:

- a transition (press or release) is **lost or out of order**, the row is void
  (`fake_desync_events`), the point was skipped, or no press was timed;
- a count is over its `max`:
  - `rw_syscalls_per_report`: read- and write-family syscalls of the loop and output threads;
  - `allocs_per_report_beyond_wakes`: their allocations, less one for each loop wake;
  - `wakes_per_report`: `epoll_wait` returns, budgeted at 1 pad only;
- `latency_ms.p99` is not under `p99_ms_below` (16.7 ms, one 60 Hz frame, at 16 pads x 1 kHz
  `all`) in any of up to three runs of the point.

Why not allocations and syscalls per report as they are: the loop makes one allocation and one
`epoll_wait` a wake, and how many reports share a wake is the scheduler's choice. The same presses
cost 1.45 allocations a report at 1 pad, 0.68 at 4 and 0.53 at 16. The counts above do not move
with it (0.400 at all three), and at 1 pad a report cannot share a wake with another pad's.
Load moves them little: a loop that falls behind reads several reports in one wake, which saves
syscalls and now and then grows a buffer. The worst seen was 8% up (0.432 against 0.400), in a
window where the cgroup was throttled for a quarter of it.

Latency is the loose one. At 16 pads x 1 kHz `all`, release, on a 4-CPU box at load average
17-26, the p99 was 0.46-2.7 ms in windows the kernel left alone: the limit is 6x the worst of
those. That box's cgroup has a CPU quota, and while it is throttled every thread stops for tens
of milliseconds: two of five runs of the check read 17.7-24.1 ms there with the loop using under
a third of a core. So a point over its limit is run again, up to three runs, and any run under
the limit passes it. A run over the limit while `cgroup_throttled_ms` is above zero is the box,
not danstick: if every run was one, the limit is reported `NOT JUDGED` and does not fail. Losses
and counts are held to in every run. A GitHub runner has no such quota, so there the limit is
always judged; that is read from how runners are built, not measured.
An unoptimized build falls behind at 16 pads (p99 26.8 ms), so a debug build is told so on stderr
and judged on counts and losses only: run the test with `--release` to judge latency.

### Ratcheting the budgets

Each point in `budgets.json` carries `measured` (the highest of 8 runs) and `max` (1.15 x that,
rounded up). When a change lowers a count, run the check a few times, write the new highest value
into `measured` and 1.15 x it into `max`, in the same commit as the change:

    target/release/danstick-bench --check crates/danstick-bench/budgets.json --jsonl /tmp/b.jsonl
    jq -s 'group_by([.pads, .streams])[] | [.[0].pads, .[0].streams,
      (map(.allocs_per_report_beyond_wakes) | max), (map(.rw_syscalls_per_report) | max),
      (map(.wakes_per_report) | max)] | @tsv' -r /tmp/b.jsonl

Raising a `max` needs its reason in the commit. `--check` sweeps exactly the pads, rates and
streams the file's points name, and a point swept with no entry fails.

## The full sweep

    target/release/danstick-bench --tier full --jsonl sweep.jsonl --md sweep.md

225 points (1-32 pads, 125/1000/8000 Hz, five streams, fast/slow/stalled), about nine minutes.
It asserts nothing. On GitHub it is the `bench-sweep` workflow, started by hand (Actions, "Run
workflow"); the JSONL and the table are the `bench-sweep` artifact and the table is the run's
summary. Read latency differences under 2x as noise until a point has been run three to five times.

## Criterion micro-benchmarks

    cd rust && cargo bench -p danstick-bench                        # everything, a few minutes
    cargo bench -p danstick-bench --bench pure -- --quick
    cargo bench -p danstick-bench --bench wake -- forward/stick

- `wake`: one `Republisher::forward` wake into the sink (`forward/{button,stick,batch16}/{mirror,xbox360}`)
  and `Motion::publish_seated` to a subscribed client (`publish_seated/{1,4}_slots`). These make
  the wake's real syscalls: a pty read, the four writes of a frame, a `sendto` a slot.
- `pure`: `shape_axis`, the debouncer, the 360 translator, and a DSU packet with its CRC.

criterion is a dev-dependency of danstick-bench alone. It compares against the last run kept in
`target/criterion`; nothing in CI runs it, and a shared runner's timings would not be worth a gate.

## On the cluster, through real uinput

    tools/cluster-bench                                  # uinput mode: presses and sticks
    tools/cluster-bench --pads 1,4 --rates 1000          # options for the uinput run
    tools/cluster-bench --pads 4 -- --tier full          # after `--`: a fake-mode sweep as well

The same pod and image as `tools/cluster-test` (`k8s/tests/`): the tree is streamed in, the bench
built `--release` there, and `uinput.jsonl`, `uinput.md` (and `fake.*`) copied to
`$DANSTICK_BENCH_OUT`, by default a new directory under `/tmp`. It exits 1 if a uinput point was
skipped. `DANSTICK_REGISTRY` names the registry to push the image to when it is not already
there; from a sandbox that is `docker-registry.kube-system.svc.cluster.local:5000`. The pods pull
it as `localhost:30500` either way. Uinput mode times presses and sticks only.

It needs `kubectl exec` with a stream, which a sandbox's proxy refuses, so from a sandbox it
stops at copying the tree in. The numbers in #66 were taken there by hand: the tree mounted as a
ConfigMap, commands run with the broker's exec, and the records written to the pod's log.
