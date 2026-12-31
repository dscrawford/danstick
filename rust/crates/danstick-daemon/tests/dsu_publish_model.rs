//! The motion server against the plain rule it replaced: who is sent which sample, and when.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use danstick_core::dsu::{self, Kind, Pad, Port, Subscribe, MAX_PACKET_BYTES, MAX_SLOTS};
use danstick_core::motion::Motion;
use danstick_daemon::dsu::{port_for, Motion as Server};

/// What one client heard: the slot, its packet counter and the sample's stamp.
type Heard = (u8, u32, u64);

/// The rule as it was first written: every pad against every subscriber, on every pass.
#[derive(Default)]
struct Model {
    clients: Vec<(usize, Subscribe, Instant, [Option<Pad>; MAX_SLOTS])>,
    counters: [u32; MAX_SLOTS],
}

impl Model {
    fn subscribe(&mut self, who: usize, subscribe: Subscribe, now: Instant) {
        let sent = match self.clients.iter().find(|client| client.0 == who) {
            Some(client) if client.1 == subscribe => client.3,
            _ => [None; MAX_SLOTS],
        };
        self.clients.retain(|client| client.0 != who);
        self.clients.push((who, subscribe, now, sent));
    }

    fn publish(&mut self, now: Instant, ports: &[Port], pads: &[Pad]) -> Vec<(usize, Heard)> {
        let cutoff = Duration::from_secs(dsu::SUBSCRIPTION_SECONDS);
        self.clients
            .retain(|client| now.saturating_duration_since(client.2) < cutoff);
        let mut out = Vec::new();
        for (port, pad) in ports.iter().zip(pads) {
            let slot = port.slot as usize;
            if slot >= MAX_SLOTS {
                continue;
            }
            let mut counted = false;
            for client in &mut self.clients {
                if !client.1.covers(port) || client.3[slot].as_ref() == Some(pad) {
                    continue;
                }
                if !counted {
                    self.counters[slot] = self.counters[slot].wrapping_add(1);
                    counted = true;
                }
                let stamp = pad.motion.timestamp_us;
                out.push((client.0, (port.slot, self.counters[slot], stamp)));
                client.3[slot] = Some(*pad);
            }
        }
        out
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % limit
    }
}

fn request(subscribe: Subscribe) -> Vec<u8> {
    let mut body = [0u8; 8];
    match subscribe {
        Subscribe::All => {}
        Subscribe::Slot(slot) => {
            body[0] = 1;
            body[1] = slot;
        }
        Subscribe::Mac(mac) => {
            body[0] = 2;
            body[2..8].copy_from_slice(&mac);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"DSUC");
    out.extend_from_slice(&dsu::PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&7u32.to_le_bytes());
    out.extend_from_slice(&(Kind::PadData as u32).to_le_bytes());
    out.extend_from_slice(&body);
    let crc = dsu::crc32(&out);
    out[8..12].copy_from_slice(&crc.to_le_bytes());
    out
}

fn drain(client: &UdpSocket) -> Vec<Heard> {
    let mut heard = Vec::new();
    let mut buffer = [0u8; MAX_PACKET_BYTES];
    while let Ok((size, _)) = client.recv_from(&mut buffer) {
        assert_eq!(size, MAX_PACKET_BYTES);
        let body = &buffer[20..];
        let counter = u32::from_le_bytes(body[12..16].try_into().expect("four bytes"));
        let stamp = u64::from_le_bytes(body[48..56].try_into().expect("eight bytes"));
        heard.push((body[0], counter, stamp));
    }
    heard
}

fn one_run(seed: u64) {
    let probe = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    let port = probe.local_addr().expect("an address").port();
    drop(probe);
    let mut server = Server::bind(port).expect("bind the motion server");
    let to = SocketAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let clients: Vec<UdpSocket> = (0..3)
        .map(|_| {
            let client = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).expect("bind");
            client.set_nonblocking(true).expect("nonblocking");
            client
        })
        .collect();
    let mut model = Model::default();
    let mut random = Random(seed);
    let mut now = Instant::now();
    // Six players so two fall outside the four slots, and each pad's sample as last moved.
    let mut stamps = [0u64; 6];
    let mut motion = [true; 6];
    for step in 0..400 {
        match random.below(10) {
            0 | 1 => {
                let who = random.below(3) as usize;
                let subscribe = match random.below(4) {
                    0 | 1 => Subscribe::All,
                    2 => Subscribe::Slot(random.below(5) as u8),
                    _ => Subscribe::Mac(dsu::mac_for_player(1 + random.below(5) as u32)),
                };
                clients[who].send_to(&request(subscribe), to).expect("ask");
                model.subscribe(who, subscribe, now);
                let ports: Vec<Port> = (1..=4).map(|player| port_for(player, true)).collect();
                server.serve_at(now, &ports);
            }
            2 => now += Duration::from_millis(random.below(2500)),
            3 => {
                let pad = random.below(6) as usize;
                motion[pad] = !motion[pad];
            }
            _ => {
                let mut ports = Vec::new();
                let mut pads = Vec::new();
                for player in 0..6usize {
                    // A pad is away from some passes, and moves in about half of the rest.
                    if random.below(5) == 0 {
                        continue;
                    }
                    if random.below(2) == 0 {
                        stamps[player] += 1000;
                    }
                    ports.push(port_for(player as u32 + 1, motion[player]));
                    pads.push(Pad {
                        motion: Motion {
                            timestamp_us: stamps[player],
                            ..Motion::default()
                        },
                        ..Pad::default()
                    });
                }
                let expected = model.publish(now, &ports, &pads);
                server.publish_at(now, &ports, &pads);
                for (who, client) in clients.iter().enumerate() {
                    let wanted: Vec<Heard> = expected
                        .iter()
                        .filter(|(to, _)| *to == who)
                        .map(|(_, heard)| *heard)
                        .collect();
                    assert_eq!(
                        drain(client),
                        wanted,
                        "seed {seed} step {step} client {who}"
                    );
                }
                assert_eq!(server.has_clients(), !model.clients.is_empty());
            }
        }
    }
}

#[test]
fn every_subscriber_hears_what_the_plain_rule_would_send() {
    for seed in 1..=40 {
        one_run(seed);
    }
}

#[test]
fn a_pad_back_at_its_slot_unchanged_reaches_whoever_subscribed_while_it_was_away() {
    let probe = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    let port = probe.local_addr().expect("an address").port();
    drop(probe);
    let mut server = Server::bind(port).expect("bind the motion server");
    let to = SocketAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let client = |subscribe| {
        let client = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).expect("bind");
        client.set_nonblocking(true).expect("nonblocking");
        client.send_to(&request(subscribe), to).expect("ask");
        client
    };
    let (one, two) = (port_for(1, true), port_for(2, true));
    let still = Pad::default();
    let first = client(Subscribe::All);
    server.serve(&[one, two]);
    server.publish(&[one, two], &[still, still]);
    assert_eq!(drain(&first).len(), 2);
    let late = client(Subscribe::All);
    server.serve(&[one]);
    server.publish(&[one], &[still]);
    assert_eq!(drain(&late).len(), 1, "the pad that is there");
    server.publish(&[one, two], &[still, still]);
    assert_eq!(drain(&late).len(), 1, "the pad that came back");
    assert!(drain(&first).is_empty(), "the first already had both");
}
