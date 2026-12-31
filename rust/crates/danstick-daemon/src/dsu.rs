//! danstick as a DSU server: motion on a stable port, by player number.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

use danstick_core::dsu::{
    self, Battery, Connected, Incoming, Link, Model, Pad, Port, Request, Subscribe, MAX_SLOTS,
    SUBSCRIPTION_SECONDS,
};
use danstick_input::VirtualPad;
use log::{debug, info, warn};

const SERVER_ID: u32 = 0x7061_646D; // "padm"

#[derive(Debug, Clone, Copy)]
struct Client {
    subscribe: Subscribe,
    last_asked: Instant,
    sent: [Option<Pad>; MAX_SLOTS],
}

#[derive(Debug)]
pub struct Motion {
    socket: UdpSocket,
    clients: HashMap<SocketAddr, Client>,
    counters: [u32; MAX_SLOTS],
    /// What the last pass published for each slot.
    last: [Option<(Port, Pad)>; MAX_SLOTS],
    /// Whether every subscriber has been through a whole pass since any of them changed.
    settled: bool,
}

impl Motion {
    pub fn bind(port: u16) -> io::Result<Motion> {
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let socket = UdpSocket::bind(address)?;
        socket.set_nonblocking(true)?;
        info!("motion server listening on {address} (DSU)");
        Ok(Motion {
            socket,
            clients: HashMap::new(),
            counters: [0; MAX_SLOTS],
            last: [None; MAX_SLOTS],
            settled: false,
        })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }

    pub fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }

    pub fn serve(&mut self, ports: &[Port]) {
        self.serve_at(Instant::now(), ports);
    }

    pub fn serve_at(&mut self, now: Instant, ports: &[Port]) {
        // Bounded: fast peers must not starve the forwarding thread.
        const MAX_PER_WAKE: usize = 32;
        let mut buffer = [0u8; dsu::MAX_PACKET_BYTES];
        for _ in 0..MAX_PER_WAKE {
            let (size, from) = match self.socket.recv_from(&mut buffer) {
                Ok(pair) => pair,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => {
                    debug!("motion server: {error}");
                    break;
                }
            };
            let Some(incoming) = dsu::parse_request(&buffer[..size]) else {
                debug!("motion server: ignoring {size} bytes from {from}");
                continue;
            };
            self.answer(now, from, incoming, ports);
        }
    }

    fn answer(&mut self, now: Instant, from: SocketAddr, incoming: Incoming, ports: &[Port]) {
        match incoming.request {
            Request::Version => self.send(from, &dsu::version_reply(SERVER_ID)),
            Request::PortInfo { slots, count } => {
                for slot in &slots[..count] {
                    let port = ports
                        .iter()
                        .find(|port| port.slot == *slot)
                        .copied()
                        .unwrap_or_else(|| Port::empty(*slot));
                    self.send(from, &dsu::port_reply(SERVER_ID, &port));
                }
            }
            Request::PadData(subscribe) => {
                let sent = match self.clients.get(&from) {
                    Some(client) if client.subscribe == subscribe => client.sent,
                    known => {
                        if known.is_none() {
                            info!("motion: {from} subscribed ({subscribe:?})");
                        }
                        // Somebody owed every picture is found by looking at every subscriber.
                        self.settled = false;
                        [None; MAX_SLOTS]
                    }
                };
                self.clients.insert(
                    from,
                    Client {
                        subscribe,
                        last_asked: now,
                        sent,
                    },
                );
            }
        }
    }

    pub fn publish(&mut self, ports: &[Port], pads: &[Pad]) {
        self.publish_at(Instant::now(), ports, pads);
    }

    /// Every seated pad's picture, to whoever subscribed.
    pub fn publish_seated(&mut self, seated: &[VirtualPad]) {
        if !self.has_clients() {
            return;
        }
        let now = Instant::now();
        if !self.begin(now) {
            return;
        }
        for vpad in seated.iter().filter(|vpad| !vpad.gone) {
            // Only the first players have a slot; the rest are not worth describing.
            if slot_of(vpad.player) as usize >= MAX_SLOTS {
                continue;
            }
            self.publish_one(&port_of(vpad), vpad.tracker.pad());
        }
        self.settled = true;
    }

    pub fn publish_at(&mut self, now: Instant, ports: &[Port], pads: &[Pad]) {
        if !self.begin(now) {
            return;
        }
        for (port, pad) in ports.iter().zip(pads) {
            self.publish_one(port, pad);
        }
        self.settled = true;
    }

    /// Starts a pass: whether anybody is still listening.
    fn begin(&mut self, now: Instant) -> bool {
        self.expire(now);
        // A pass that looks at every subscriber says afresh what each slot was sent.
        if !self.settled {
            self.last = [None; MAX_SLOTS];
        }
        !self.clients.is_empty()
    }

    /// One pad's picture to each subscriber who has not been sent it.
    fn publish_one(&mut self, port: &Port, pad: &Pad) {
        let slot = port.slot as usize;
        if slot >= MAX_SLOTS {
            return;
        }
        // Unchanged since every subscriber was sent it: nobody to look for.
        if self.settled && self.last[slot] == Some((*port, *pad)) {
            return;
        }
        let mut packet = None;
        for (address, client) in &mut self.clients {
            if !client.subscribe.covers(port) || client.sent[slot].as_ref() == Some(pad) {
                continue;
            }
            let counter = &mut self.counters[slot];
            let packet = packet.get_or_insert_with(|| {
                *counter = counter.wrapping_add(1);
                dsu::pad_packet(SERVER_ID, port, *counter, pad)
            });
            send(&self.socket, *address, packet);
            client.sent[slot] = Some(*pad);
        }
        self.last[slot] = Some((*port, *pad));
    }

    /// Forget anyone who has not asked lately.
    fn expire(&mut self, now: Instant) {
        let cutoff = Duration::from_secs(SUBSCRIPTION_SECONDS);
        self.clients.retain(|address, client| {
            let alive = now.saturating_duration_since(client.last_asked) < cutoff;
            if !alive {
                info!("motion: {address} stopped asking");
            }
            alive
        });
    }

    fn send(&self, to: SocketAddr, packet: &[u8]) {
        send(&self.socket, to, packet);
    }
}

fn send(socket: &UdpSocket, to: SocketAddr, packet: &[u8]) {
    match socket.send_to(packet, to) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            debug!("motion: {to} is not draining, dropping a sample");
        }
        Err(error) => warn!("motion: could not answer {to}: {error}"),
    }
}

/// What danstick would tell a consumer about each seated pad's slot right now.
pub fn ports_of(seated: &[VirtualPad]) -> Vec<Port> {
    seated
        .iter()
        .filter(|vpad| !vpad.gone)
        .map(port_of)
        .collect()
}

fn port_of(vpad: &VirtualPad) -> Port {
    let has_motion = vpad.sensor.is_some() || vpad.source.motion().is_some();
    port_for(vpad.player, has_motion)
}

/// Whether a seat is one of the few a client can be told about: only its reads change a packet.
pub fn has_slot(vpad: &VirtualPad) -> bool {
    (slot_of(vpad.player) as usize) < MAX_SLOTS
}

/// The DSU slot a player's pad is described at.
fn slot_of(player: u32) -> u8 {
    player.saturating_sub(1) as u8
}

pub fn port_for(player: u32, has_motion: bool) -> Port {
    Port {
        slot: slot_of(player),
        connected: Connected::Yes,
        model: if has_motion {
            Model::FullGyro
        } else {
            Model::None
        },
        link: Link::Usb,
        mac: dsu::mac_for_player(player),
        battery: Battery::Full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_one_is_slot_zero() {
        assert_eq!(port_for(1, true).slot, 0);
        assert_eq!(port_for(4, true).slot, 3);
    }

    #[test]
    fn a_pad_without_a_gyro_says_so() {
        assert_eq!(port_for(1, true).model, Model::FullGyro);
        assert_eq!(port_for(1, false).model, Model::None);
    }

    #[test]
    fn a_player_keeps_their_address_across_a_reconnect() {
        assert_eq!(port_for(2, true).mac, port_for(2, false).mac);
        assert_ne!(port_for(2, true).mac, port_for(3, true).mac);
    }
}
