//! One loop wake's work on real descriptors: `Republisher::forward` into a sink, and the DSU
//! server's publish to a subscribed client.

use std::hint::black_box;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, Criterion};
use danstick_bench::fake::{state_report, subscribe, Rig, BUTTONS, REPORT_BYTES};
use danstick_daemon::dsu::{ports_of, Motion};

type Report = [u8; REPORT_BYTES];
/// What a pad sends before one wake, by turn.
type Feed = fn(u32) -> Vec<Report>;

/// Four stick values that differ from those of the turn and the step before.
fn sticks(turn: u32, step: i16) -> [i16; 4] {
    let value = 6000 + 2000 * step + 1000 * (turn % 2) as i16;
    [value, -value, value, -value]
}

/// A press on odd turns and its release on even ones.
fn button(turn: u32) -> Vec<Report> {
    let held = if turn % 2 == 1 { BUTTONS[0].0 } else { 0 };
    vec![state_report(turn as u8, held, [0; 4], 0, 0)]
}

/// Both sticks moved in one report.
fn stick(turn: u32) -> Vec<Report> {
    vec![state_report(turn as u8, 0, sticks(turn, 0), 0, 0)]
}

/// Four reports read in one wake: fifteen axis changes and the frame's end.
fn batch(turn: u32) -> Vec<Report> {
    let mut last = sticks(turn, 3);
    last[3] = sticks(turn, 2)[3];
    let mut reports: Vec<Report> = (0..3)
        .map(|step| state_report(step as u8, 0, sticks(turn, step), 0, 0))
        .collect();
    reports.push(state_report(3, 0, last, 0, 0));
    reports
}

fn forward(criterion: &mut Criterion) {
    let feeds: [(&str, Feed, usize); 3] = [
        ("button", button, 2),
        ("stick", stick, 5),
        ("batch16", batch, 16),
    ];
    let mut group = criterion.benchmark_group("forward");
    for (layout, xbox) in [("mirror", false), ("xbox360", true)] {
        for (name, feed, events) in feeds {
            let mut rig = Rig::new(1, xbox).expect("a pty and a sink");
            let mut turn = 0;
            // A pad's first reports say everything it has; the ones after say what changed.
            for primed in [false, false, true, true] {
                turn += 1;
                rig.feed(0, &feed(turn)).expect("fed");
                let pumped = rig.republisher.forward(0);
                assert!(!primed || pumped.events == events, "{name}: {pumped:?}");
            }
            group.bench_function(format!("{name}/{layout}"), |bencher| {
                bencher.iter_custom(|iterations| {
                    let mut spent = Duration::ZERO;
                    for _ in 0..iterations {
                        turn += 1;
                        rig.drain();
                        rig.feed(0, &feed(turn)).expect("fed");
                        let start = Instant::now();
                        black_box(rig.republisher.forward(0));
                        spent += start.elapsed();
                    }
                    spent
                });
            });
        }
    }
    group.finish();
}

fn publish(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("publish_seated");
    for slots in [1usize, 4] {
        let mut rig = Rig::new(slots, true).expect("ptys and sinks");
        let local = |port| SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let probe = UdpSocket::bind(local(0)).expect("a port");
        let to = SocketAddr::from(local(probe.local_addr().expect("its address").port()));
        drop(probe);
        let mut server = Motion::bind(to.port()).expect("the motion server");
        let client = UdpSocket::bind(local(0)).expect("a client");
        client.set_nonblocking(true).expect("nonblocking");
        let mut packet = [0u8; 128];
        let mut asked: Option<Instant> = None;
        let mut turn = 0u32;
        // A new gyro sample on every pad, and a client that is subscribed and has read the last.
        let mut prepare = |rig: &mut Rig, server: &mut Motion| -> usize {
            if asked.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
                subscribe(&client, to);
                server.serve(&ports_of(&rig.republisher.pads));
                asked = Some(Instant::now());
            }
            let mut heard = 0;
            while client.recv_from(&mut packet).is_ok() {
                heard += 1;
            }
            turn += 1;
            let sample = state_report(turn as u8, 0, [0; 4], turn * 1000, (turn % 2000) as i16);
            for pad in 0..slots {
                rig.feed(pad, &[sample]).expect("fed");
                rig.republisher.forward(pad);
            }
            heard
        };
        prepare(&mut rig, &mut server);
        server.publish_seated(&rig.republisher.pads);
        assert_eq!(prepare(&mut rig, &mut server), slots, "a packet a slot");
        group.bench_function(format!("{slots}_slots"), |bencher| {
            bencher.iter_custom(|iterations| {
                let mut spent = Duration::ZERO;
                for _ in 0..iterations {
                    prepare(&mut rig, &mut server);
                    let start = Instant::now();
                    server.publish_seated(black_box(&rig.republisher.pads));
                    spent += start.elapsed();
                }
                spent
            });
        });
    }
    group.finish();
}

criterion_group!(benches, forward, publish);
criterion_main!(benches);
