# The Steam Deck's own controls

Status: **recorded and tested, with two known disagreements.** Written
2026-09-21 against a Deck (Galileo) on SteamOS neptune `6.16.12-valve24.5`.

## The device

`28de:1205`, three HID interfaces on one USB device:

    3-3:1.0   05 01 09 02   mouse     -> hidraw0, "Valve Software Steam Controller"
    3-3:1.1   05 01 09 06   keyboard  -> hidraw1, "Valve Software Steam Controller"
    3-3:1.2   06 ff ff 09 01  vendor  -> hidraw3, the gamepad and the IMU

Like the Puck, it boots in lizard mode: the first two interfaces are a real
mouse and a real keyboard, so the thing works in a BIOS. Unlike the Puck, the
kernel drives it — `hid-steam` is bound to all three, and on the vendor
interface it publishes two nodes of its own:

    Steam Deck                 event, js  -- the pad
    Steam Deck Motion Sensors  event, js  -- accelerometer and gyro

## The thing that surprises everybody

**`hid-steam` withdraws the pad for anyone who opens the hidraw node**, and
Steam is such a client. So on a Deck as it normally runs, there is no
`Steam Deck` node at all: `danstick list` sees the lizard keyboard and mouse, and
Steam's virtual `28de:11ff` mirror standing in for the built-in controls.

    systemctl --user stop app-steam@autostart.service   # the node appears
    systemctl --user start app-steam@autostart.service  # and goes again

That is not a fault and there is nothing to fix in the kernel: it is how one
device gets driven by one thing at a time. It does mean the two representations
are never both present. So danstick keeps one Steam mirror standing in for the
Deck whenever a `28de:1205` hidraw node is present with no `Steam Deck` event
node, even beside another pad; see `pad::without_steam_mirrors`.

In Game Mode Steam also wraps every other pad it can -- an Xbox pad, and each
of danstick's 360 clones, which is every fixed slot. Seating watches all of
Steam's pads and tells them apart by timing (`danstick_core::echo`): the one
repeating a clone is nobody, the one repeating an Xbox pad is held with the
Xbox pad's seat, and the Deck's, repeating nothing danstick reads, is the Deck.

A Steam pad's name is only its slot, `Microsoft X-Box 360 pad N`, and Steam
renumbers slots when controllers come, go or are reordered. So its profile is
keyed by the controller Steam says is in that slot, read from the file
`SteamVirtualGamepadInfo` names (Steam's `config/virtualgamepadinfo.txt`;
`DANSTICK_STEAM_PAD_INFO` overrides the path): `28de_11ff_Steam_pad_of_28de_1205.json`
for the Deck's own controls, whichever slot they are in. It stays a `28de:11ff`
profile, because Steam's pad numbers its buttons its own way, not as the
`Steam Deck` node does. A slot Steam says nothing of keeps the name-keyed file,
and a profile saved before this is still found under its slot name until the
next save writes the new one. On 2027-01-01 a map saved for pad 0 (Select also
Guide) followed the Deck until the owner reordered Steam's controllers (GOTG
#579).

## Why it is not an Xbox pad

Four things, all measured, all in `fakepad::STEAM_DECK`:

| | an Xbox pad | a Steam Deck |
| --- | --- | --- |
| d-pad | `ABS_HAT0X/Y`, -1..1 | `BTN_DPAD_UP..RIGHT`, four keys |
| `ABS_HAT0X/Y` | the d-pad | **the left trackpad**, -32767..32767 |
| triggers | `ABS_Z`/`ABS_RZ`, 0..255 | `ABS_HAT2Y`/`ABS_HAT2X`, 0..32767 |
| x and y | `BTN_X`/`BTN_Y` (0x133/0x134) | the same codes |

X and Y bit too, and not only here. `hid-steam` writes `BTN_X` for the west
button, as xpad does, and `BTN_X` *is* `BTN_NORTH` — the legacy spelling of a
positional code. danstick used to read every pad positionally and swapped X
and Y on all of them; it now reads by the vendor, as SDL does: Sony and
Nintendo by position, everyone else by xpad's names (`standard::Faces`,
danstick#7).

`ABS_HAT0X/Y` was the other one that bit, and it is fixed: `guess.rs` now
refuses a hat that is not -1..1, so the d-pad comes from the keys and not from
the trackpad the player's left thumb rests on.

## What is tested

`rust/crates/danstick-input/tests/steam_deck.rs` holds the fixture against SDL's
own database line for the same GUID, and asserts:

* the two agree on every control but the two triggers, named in the test;
* the d-pad comes from keys, and a real hat still reads as a d-pad;
* the grips are SDL's four paddles, in the order the fixture names them;
* the triggers are the digital `BTN_TL2`/`BTN_TR2`, and why.

`fakepad.rs` holds the declaration itself: codes, ranges, fuzz.

Also corrected here: Steam's mirror (`STEAM_VIRTUAL`) was recorded from this
Deck at the same time. Its sticks stop at -32767, not xpad's -32768 — the
fixture used to claim it was byte-for-byte xpad's table, and it is not.

## What is not done

**The triggers are digital.** SDL binds them to `a9`/`a8`, counting
`ABS_HAT2X/Y` among the axes because their range is not a hat's.
`binding::axis_index` excludes `0x10..0x18` outright, so danstick cannot spell
those indices at all and falls back to `BTN_TL2`/`BTN_TR2`. Fixing it means
teaching the axis numbering the same rule `guess.rs` just learned, and that
changes frozen corpus answers.

## Rumble

A seat's clone advertises `FF_RUMBLE`, and danstick plays the game's effects
itself, as ff-memless would: summed, with their length, delay and count, sent
as SDL3's `HIDAPI_DriverSteamDeck_RumbleJoystick` sends them (feature report
`0xEB`) and resent every `SDL_RUMBLE_RESEND_MS` (2 s) while the motors run.
`tests/steam_deck.rs` checks the report byte for byte against SDL's struct.
Not yet felt on a Deck. To check, with the Deck seated as player 1:

    node=$(grep -l '^danstick Player 1$' /sys/class/input/event*/device/name | cut -d/ -f5)
    nix shell nixpkgs#linuxConsoleTools -c fftest /dev/input/$node

`fftest`'s "Strong rumble" and "Weak rumble" should each run for about a
second and stop.

## Reproducing the capture

`tools/deckprobe.py` dumps one evdev node's whole declaration as JSON. Copy it
to the Deck, stop Steam, run it, start Steam:

    scp tools/deckprobe.py deck@<host>:/tmp/
    ssh deck@<host> 'systemctl --user stop app-steam@autostart.service &&
                     python3 /tmp/deckprobe.py "Steam Deck";
                     systemctl --user start app-steam@autostart.service'

## Reading the controls while Steam holds them

**Off unless `DANSTICK_DECK_HIDRAW=1`.** A Deck read this way beside Steam was
seen with its buttons back in lizard mode (keys, not a pad) in GOTG sessions, so
the source waits for that cause to be understood.

Before it is on by default again (audit, 2026-12-21): one long-lived fd per
Deck, shared by seating and the republisher, so danstick's count on the node
never passes through zero on a seat change; never a write while Steam owns the
node (today's source is read-only); the fd closed on purpose when Steam's
mirrors (28de:11ff) go, since that last close is what lets hid-steam restore
lizard mode and its own node. Every open and close is logged (`deck: opened`,
`deck: closed`) to set beside the kernel's `Steam Deck '<serial>' connected`
lines.

With Steam up, danstick reads the Deck's vendor hidraw node itself
(`danstick_input::deck`), beside Steam, and seats it as `Steam Deck`. Steam's
mirror has no back buttons, and the reports do. They are decoded as hid-steam's
`steam_do_deck_input_event` decodes them, onto the codes the `Steam Deck` node
declares (`fakepad::STEAM_DECK`, held to it by a test), so a profile walked on
the node is the same profile here. Discovery uses it only when there is no
`Steam Deck` node, and once the Deck is readable its Steam mirror is dropped
like any other pad's.

It only reads. Steam keeps the Deck out of lizard mode. If Steam quits while a
seat is read this way, the node does not come back while danstick holds the
hidraw open, and the firmware's lizard mode returns until the seat goes. The
decoding comes from hid-steam.c, not from a capture of the reports.
