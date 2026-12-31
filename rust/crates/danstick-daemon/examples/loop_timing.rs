//! Times the loop thread's scans and the DSU publish, for a machine made by `tools/fake_input_tree.py`.
//!
//!     tools/in-fake-tree ROOT target/release/examples/loop_timing scan [passes]
//!     target/release/examples/loop_timing dsu [pads] [clients]
//!
//! `LOOP_TIMING_ONLY=discover` times only the lines with that in their name; `list` prints what
//! discovery found instead, to compare two builds.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeSet;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use danstick_core::dsu::{Kind, Pad as DsuPad, PROTOCOL_VERSION};
use danstick_daemon::dsu::{port_for, Motion};
use danstick_daemon::hotplug;
use danstick_input::{inventory, pad, siblings, triton};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: every call is passed straight to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the pointer came from `alloc` above.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// One line: the first run, then the least, middle and most of the rest, and allocations a run.
fn time<T>(what: &str, passes: usize, mut run: impl FnMut() -> T) {
    // Times only the lines the variable names, so an strace sees nothing else.
    if std::env::var("LOOP_TIMING_ONLY").is_ok_and(|only| !what.contains(&only)) {
        return;
    }
    let started = Instant::now();
    std::hint::black_box(run());
    let cold = started.elapsed();
    let mut took: Vec<Duration> = Vec::with_capacity(passes);
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..passes {
        let started = Instant::now();
        std::hint::black_box(run());
        took.push(started.elapsed());
    }
    let allocations = (ALLOCATIONS.load(Ordering::Relaxed) - before) / passes.max(1) as u64;
    took.sort();
    let us = |duration: Duration| duration.as_secs_f64() * 1e6;
    let (least, middle, most) = match took.as_slice() {
        [] => (0.0, 0.0, 0.0),
        all => (us(all[0]), us(all[all.len() / 2]), us(all[all.len() - 1])),
    };
    println!(
        "{what:<34} first {:>10.1} us | then min {least:>9.1} median {middle:>9.1} max {most:>9.1} us \
         | {allocations} allocs/pass",
        us(cold)
    );
}

fn scan(passes: usize) {
    let found = pad::discover_all(pad::Filter::default()).unwrap_or_default();
    if std::env::var("LOOP_TIMING_ONLY").as_deref() == Ok("list") {
        for pad in &found.pads {
            println!("{pad:?}");
        }
        for device in inventory::events().unwrap_or_default() {
            println!("{}", device.syspath().display());
        }
    }
    let nodes = hotplug::event_nodes();
    println!(
        "{} event nodes, {} pads offered, {} dropped",
        nodes.len(),
        found.pads.len(),
        found.dropped.len()
    );
    // A second thread has an empty inventory, so its first pass is a cold one.
    let cold = std::thread::spawn(move || {
        time("discover_all (cold = first)", passes, || {
            pad::discover_all(pad::Filter::default()).map(|found| found.pads.len())
        });
    });
    let _ = cold.join();
    time("inventory::events", passes, || {
        inventory::events().map(|devices| devices.len())
    });
    time("triton::slots(false)", passes, || {
        triton::slots(false).len()
    });
    time("triton::slots(true)", passes, || triton::slots(true).len());
    time("hotplug::event_nodes", passes, hotplug::event_nodes);
    time("event_nodes clone + compare", passes, || {
        nodes.clone() == nodes
    });
    let pads: Vec<&pad::Pad> = found.pads.iter().collect();
    time("siblings::scan", passes, || siblings::scan(&pads).len());
    let known = siblings::scan(&pads);
    time("siblings::of, every pad", passes, || {
        pads.iter()
            .flat_map(|pad| siblings::of(pad, &known))
            .collect::<BTreeSet<PathBuf>>()
            .len()
    });
    time("still_there, every pad", passes, || {
        pads.iter().filter(|pad| pad::still_there(pad)).count()
    });
    time("pad::clone_nodes", passes, || pad::clone_nodes().len());
}

fn dsu(pads: usize, clients: usize) -> std::io::Result<()> {
    let probe = UdpSocket::bind("127.0.0.1:0")?;
    let server = probe.local_addr()?;
    drop(probe);
    let mut motion = Motion::bind(server.port())?;
    // A pad data request for every slot, as Cemu sends it.
    let mut request = Vec::new();
    request.extend_from_slice(b"DSUC");
    request.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    request.extend_from_slice(&12u16.to_le_bytes());
    request.extend_from_slice(&[0u8; 8]);
    request.extend_from_slice(&(Kind::PadData as u32).to_le_bytes());
    request.extend_from_slice(&[0u8; 8]);
    let mut sockets = Vec::new();
    for _ in 0..clients {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_nonblocking(true)?;
        socket.send_to(&request, server)?;
        sockets.push(socket);
    }
    let ports: Vec<_> = (1..=pads as u32)
        .map(|player| port_for(player, true))
        .collect();
    let mut state = vec![DsuPad::default(); pads];
    motion.serve(&ports);
    println!(
        "{pads} pads, {clients} clients (subscribed: {})",
        motion.has_clients()
    );
    motion.publish(&ports, &state);
    let mut buffer = [0u8; 128];
    let mut stamp = 0u64;
    time("publish, nothing changed", 20_000, || {
        motion.publish(&ports, &state)
    });
    time("publish, one pad changed", 20_000, || {
        stamp += 1000;
        state[0].motion.timestamp_us = stamp;
        motion.publish(&ports, &state);
        for socket in &sockets {
            while socket.recv_from(&mut buffer).is_ok() {}
        }
    });
    time("the client drain alone", 20_000, || {
        for socket in &sockets {
            while socket.recv_from(&mut buffer).is_ok() {}
        }
    });
    let packet = danstick_core::dsu::pad_reply(1, &ports[0], 1, &state[0]);
    time("pad_reply (encode + crc)", 200_000, || {
        danstick_core::dsu::pad_reply(1, &ports[0], stamp as u32, &state[0]).len()
    });
    time("crc32 of one packet", 200_000, || {
        danstick_core::dsu::crc32(std::hint::black_box(&packet))
    });
    Ok(())
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize, default: usize| {
        args.get(at)
            .and_then(|text| text.parse().ok())
            .unwrap_or(default)
    };
    match args.first().map(String::as_str) {
        Some("scan") => scan(number(1, 50)),
        Some("dsu") => dsu(number(1, 4), number(2, 1))?,
        _ => eprintln!("usage: loop_timing scan [passes] | dsu [pads] [clients]"),
    }
    Ok(())
}
