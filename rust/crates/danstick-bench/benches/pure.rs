//! The hot path's pure pieces: tuning, the debouncer, the 360 translator and a DSU packet.

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion};
use danstick_bench::fake::{Rig, BUTTONS};
use danstick_core::calibration::Declared;
use danstick_core::dsu;
use danstick_core::tuning::{Debouncer, Tuning};
use danstick_daemon::dsu::port_for;

const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Z: u16 = 2;

fn declared(minimum: i32, maximum: i32) -> Declared {
    Declared {
        minimum,
        maximum,
        value: 0,
        flat: 0,
    }
}

fn tuning(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("shape_axis");
    let (stick, trigger) = (declared(-32768, 32767), declared(0, 255));
    let untuned = Tuning::default();
    let mut tuned = Tuning::default();
    tuned.deadzone.insert(ABS_X, 0.1);
    tuned.deadzone.insert(ABS_Z, 0.1);
    group.bench_function("untuned", |bencher| {
        bencher.iter(|| untuned.shape_axis(ABS_X, black_box(12000), Some(&stick)));
    });
    group.bench_function("stick_deadzone", |bencher| {
        bencher.iter(|| tuned.shape_axis(ABS_X, black_box(12000), Some(&stick)));
    });
    group.bench_function("trigger_deadzone", |bencher| {
        bencher.iter(|| tuned.shape_axis(ABS_Z, black_box(120), Some(&trigger)));
    });
    group.finish();
}

fn debouncer(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("debouncer");
    let code = BUTTONS[0].1;
    let mut off = Debouncer::new(0);
    group.bench_function("off_tap", |bencher| {
        bencher.iter(|| {
            (
                off.key(code, black_box(1), 0),
                off.key(code, black_box(0), 0),
            )
        });
    });
    let mut held = Debouncer::new(5);
    let mut now_ms = 0;
    group.bench_function("5ms_tap_and_flush", |bencher| {
        bencher.iter(|| {
            now_ms += 10;
            held.key(code, black_box(1), now_ms);
            held.key(code, black_box(0), now_ms);
            held.due(now_ms + 5)
        });
    });
    group.finish();
}

fn translator(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("xbox_translate");
    let rig = Rig::new(1, true).expect("a pty and a sink");
    let seated = rig.republisher.pads[0].translator.as_ref();
    let mut translator = seated.expect("a 360 clone translates").clone();
    let code = BUTTONS[0].1;
    assert!(
        !translator.translate(EV_KEY, code, 1).is_empty(),
        "a press comes out"
    );
    group.bench_function("button_tap", |bencher| {
        bencher.iter(|| {
            let pressed = translator.translate(EV_KEY, black_box(code), 1);
            (pressed, translator.translate(EV_KEY, black_box(code), 0))
        });
    });
    assert!(
        !translator.translate(EV_ABS, ABS_X, 9000).is_empty(),
        "a stick comes out"
    );
    let mut value = 0;
    group.bench_function("stick_axis", |bencher| {
        bencher.iter(|| {
            value = (value + 1000) % 30000;
            translator.translate(EV_ABS, ABS_X, black_box(value))
        });
    });
    group.finish();
}

fn packet(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("dsu");
    let (port, pad) = (port_for(1, true), dsu::Pad::default());
    let mut counter = 0u32;
    group.bench_function("pad_reply", |bencher| {
        bencher.iter(|| {
            counter = counter.wrapping_add(1);
            dsu::pad_reply(0x7061_646D, &port, black_box(counter), &pad)
        });
    });
    let built = dsu::pad_reply(0x7061_646D, &port, 1, &pad);
    assert_eq!(built.len(), dsu::MAX_PACKET_BYTES);
    group.bench_function("crc32_of_a_packet", |bencher| {
        bencher.iter(|| dsu::crc32(black_box(&built)));
    });
    group.finish();
}

criterion_group!(benches, tuning, debouncer, translator, packet);
criterion_main!(benches);
