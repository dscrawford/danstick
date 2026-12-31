#!/usr/bin/env python3
"""Is rumble lag in danstick or over the air? (danstick#62)

Reads the Puck's hidraw beside danstick (hidraw lets two readers in) and
player 1's clone, and plays rumble on the clone as a game would: a new level
every 2 ms. Three 15 s phases, left stick wiggled the whole time:

  quiet    no rumble
  rumble   rumble reaching the Puck
  dropped  the same rumble, the seat's rumble switched off in danstick

Per phase: how steadily the Puck's reports arrive (the radio), and how long a
changed report takes to come out of the clone (danstick).
"""

import glob
import json
import os
import select
import socket
import statistics
import sys
import time

import evdev
from evdev import ecodes, ff

PHASE = float(os.environ.get("PROBE_SECONDS", "15"))


def find_hidraw():
    if os.environ.get("PUCK_HIDRAW"):
        return os.environ["PUCK_HIDRAW"]
    for uevent in sorted(glob.glob("/sys/class/hidraw/hidraw*/device/uevent")):
        text = open(uevent).read()
        if "000028DE:" in text.upper() and "HID_NAME" in text:
            node = "/dev/" + uevent.split("/")[4]
            try:
                fd = os.open(node, os.O_RDONLY | os.O_NONBLOCK)
            except OSError:
                continue
            r, _, _ = select.select([fd], [], [], 0.5)
            if r and os.read(fd, 64)[:1] in (b"\x42", b"\x45", b"\x47"):
                os.close(fd)
                return node
            os.close(fd)
    sys.exit("no Steam Controller hidraw sending state reports (set PUCK_HIDRAW=/dev/hidrawN)")


def find_clone():
    for path in evdev.list_devices():
        dev = evdev.InputDevice(path)
        if dev.name == "danstick Player 1":
            return evdev.InputDevice(path) if os.access(path, os.W_OK) else sys.exit(f"{path} is not writable: can't play rumble on it")
    sys.exit("no 'danstick Player 1': is the Puck seated?")


def seat_rumble(on):
    path = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "danstick", "danstick.sock")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.connect(path)
        sock.sendall(json.dumps({"cmd": "rumble", "player": 1, "on": on}).encode() + b"\n")
        time.sleep(0.2)


def effect(level, effect_id=-1):
    return ff.Effect(ecodes.FF_RUMBLE, effect_id, 0, ff.Trigger(0, 0), ff.Replay(0, 0),
                     ff.EffectType(ff_rumble_effect=ff.Rumble(strong_magnitude=level, weak_magnitude=level)))


def phase(name, hid, clone, rumble):
    arrivals, latencies, pending = [], [], []
    last_report = None
    effect_id = clone.upload_effect(effect(0x8000)) if rumble else None
    if rumble:
        clone.write(ecodes.EV_FF, effect_id, 1)
    start = time.monotonic()
    next_ff = start
    tick = 0
    print(f"-- {name}: wiggle the left stick for {PHASE:.0f} s", flush=True)
    while (now := time.monotonic()) - start < PHASE:
        if rumble and now >= next_ff:
            tick += 1
            level = 0x4000 + (tick * 977) % 0xA000
            clone.upload_effect(effect(level, effect_id))
            clone.write(ecodes.EV_FF, effect_id, 1)
            next_ff = now + 0.002
        r, _, _ = select.select([hid, clone.fd], [], [], 0.002)
        stamp = time.monotonic()
        if hid in r:
            while True:
                try:
                    report = os.read(hid, 64)
                except BlockingIOError:
                    break
                if report[:1] not in (b"\x42", b"\x45", b"\x47"):
                    continue
                arrivals.append(stamp)
                body = report[2:]
                if last_report is not None and body != last_report:
                    pending.append(stamp)
                last_report = body
        if clone.fd in r:
            try:
                events = list(clone.read())
            except BlockingIOError:
                events = []
            if any(e.type in (ecodes.EV_ABS, ecodes.EV_KEY) for e in events) and pending:
                latencies.append((stamp - pending[0]) * 1000)
                pending.clear()
        pending = [p for p in pending if stamp - p < 0.2]
    if rumble:
        clone.write(ecodes.EV_FF, effect_id, 0)
        clone.erase_effect(effect_id)
    gaps = [(b - a) * 1000 for a, b in zip(arrivals, arrivals[1:])] or [0]
    q = lambda xs, p: sorted(xs)[min(len(xs) - 1, int(len(xs) * p))] if xs else float("nan")
    row = {
        "reports_per_s": len(arrivals) / PHASE,
        "gap_p50": q(gaps, 0.5), "gap_p99": q(gaps, 0.99), "gap_max": max(gaps),
        "lat_p50": q(latencies, 0.5), "lat_p95": q(latencies, 0.95), "lat_max": max(latencies, default=float("nan")),
        "changes": len(latencies),
    }
    print(f"   puck reports {row['reports_per_s']:.0f}/s, gap p50 {row['gap_p50']:.1f} p99 {row['gap_p99']:.1f} max {row['gap_max']:.1f} ms"
          f" | report->clone p50 {row['lat_p50']:.1f} p95 {row['lat_p95']:.1f} max {row['lat_max']:.1f} ms ({row['changes']} changes)", flush=True)
    return row


def main():
    node = find_hidraw()
    clone = find_clone()
    print(f"== puck {node}, clone {clone.path} ({clone.name})")
    hid = os.open(node, os.O_RDONLY | os.O_NONBLOCK)
    rows = {"quiet": phase("quiet", hid, clone, False), "rumble": phase("rumble", hid, clone, True)}
    seat_rumble(False)
    try:
        rows["dropped"] = phase("dropped", hid, clone, True)
    finally:
        seat_rumble(True)
    quiet, rumble, dropped = rows["quiet"], rows["rumble"], rows["dropped"]
    air = rumble["gap_p99"] > 2 * max(quiet["gap_p99"], 1) or rumble["reports_per_s"] < 0.8 * quiet["reports_per_s"]
    host = rumble["lat_p95"] > dropped["lat_p95"] + 8
    print("== verdict:", "OVER THE AIR: the Puck's reports thin out or bunch up while it rumbles" if air else "radio steady",
          "|", "IN DANSTICK: reports arrive but the clone is late while rumble is written" if host else "danstick keeps up")
    print(json.dumps(rows))


main()
