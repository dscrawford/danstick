# The `controller` event

## A controller that binds itself

`controller.autobound` in `list --json` says danstick can bind this pad
correctly with no capture: it speaks the kernel's gamepad convention, so its
controls are read off the codes rather than guessed at. A picker can use it to
say *this already works, remap only if you want to* instead of sending
everybody through a wizard.

It is separate from `configured`, which means a capture has been **recorded**.
A pad can be `autobound: true, configured: false` -- working, and never
walked through anything -- and a capture always wins where one exists, so
remapping stays available and stays optional.

## Tuning a controller that misbehaves

```json
{"cmd": "tune", "player": 2, "deadzone": 0.15}
{"cmd": "tune", "signature": "0079:1843:...", "debounce_ms": 30, "ignore_axes": [2]}
{"cmd": "tune", "player": 2, "reset": true}
```

Calibration measures where a stick rests; this is what a person *sets* when
measuring is not enough -- a stick that wanders, a switch that bounces, a
trigger that fires on its own. Every setting lives with the **physical
controller** and follows it to whatever seat it takes, and is applied to
everything danstick publishes for it, after calibration: the virtual pad and
the motion server both see the tuned stream.

| field | meaning |
|---|---|
| `deadzone` | one number, 0 to 1: a band of that fraction of each stick's and trigger's travel that reads as untouched, on every axis `ABS_X`..`ABS_RZ` the pad declares. Or an object of ABS code to number, for one axis. Around the middle for a stick, above the minimum for a trigger; outside it the travel is stretched so full deflection still reaches the end. |
| `debounce_ms` | hold every release back this long, and swallow a press that arrives inside it. A bouncing switch produces exactly that pair, which a game reads as a double tap. At most 500. |
| `ignore_axes`, `ignore_buttons` | event codes dropped entirely, for a part that is simply broken. |
| `reset` | start from nothing before applying the rest. |

Only what is mentioned changes. `player` names a seated pad; `signature` finds
one that is plugged in whether seated or not, so a stick noticed drifting on
the setup screen can be tuned before anyone presses anything. The answer is
one event:

```json
{"event": "tuned", "player": 2, "signature": "...", "tuning": {"deadzone": {"0": 0.15, "1": 0.15}, "debounce_ms": 30}}
```

or an `error` saying which field was not what it claimed to be. A seated pad
is retuned **in place**: its clone is not rebuilt, so a game in progress sees
no disconnect. `list --json` reports the same object under
`controller.tuning`, and `danstick tune` is the same thing from a shell.

## Seating: taking a seat with no session

```json
{"cmd": "seating", "open": true, "players": 4}
{"cmd": "seating", "open": true, "players": 4, "hold": 1.5}
{"cmd": "seating", "open": false}
```

While it is open, holding a button on a controller that **holds no seat**
claims the lowest free one after the hold -- the same hold `begin` uses -- and
danstick republishes and rewrites every consumer's config exactly as
`accept` does. The same `progress` and `claim` events are emitted, so a
front-end draws it the way it draws a seat taken on the setup screen.

The difference is that **no session is opened and nothing is grabbed**. The
pads are read ungrabbed, so a press still reaches whatever has focus and
nobody else's controller stops working. That is the point: the moments a
controller needs a seat -- somebody arriving mid-game, a pad swapped for a
charged one, a controller switched on after the picker started -- are the
moments a modal screen is most expensive.

Two bounds make it safe to leave on:

* **Only unseated pads.** A pad holding a seat is being played with, and
  holding B to block in a fighting game must not reseat anybody.
* **Only free seats.** With every seat taken a held pad does nothing until
  somebody leaves. A seat whose controller is merely *away* still counts as
  taken -- it is coming back.

Seating suspends itself while an assignment session is open: the session grabs
every pad and is about to rewrite the roster, so reading underneath it would
claim a seat the user is in the middle of assigning. `begin` is still the way
to *reorder* seats, which is something done with everybody's attention.

### The order a seat is announced in

`claim`, then `state` with the new seat in it, then the consumers' files are
written, then `controller` with `"action": "added"`. The seat is live -- its
clone is on the air and forwarding -- by the time `state` says so, and nothing
in `state` depends on the emulators' files, so it does not wait for them: how
full the room is no longer decides how soon a front-end sees somebody sit
down. On one desk, `claim` to `state` is about a millisecond for the first
seat and the fourth alike; the files follow some tens of milliseconds later.

**Wait for `controller` `added` before reading the files.** It is the event
that names them -- the clone's node, the SDL line -- and it is sent after
they are written. A launch that reads `env.sh` the moment it sees `state` can
read the previous room's.

### How long the hold is

`hold` is that length in seconds, `0.05` to `10.0`, and `0.25` for anybody who
does not ask. The right length differs by screen -- a launch gate wants
deliberation, a mid-game join wants to be quick -- so it is on the command
rather than only on the daemon, and it needs no restart. **Omitted, it leaves
the length as it was**, so a caller that does not care never resets one that
does.

`DANSTICK_HOLD_SECONDS` sets what a daemon starts with, for a front-end that
starts its own (`serve --fresh --follow`) and would rather not say it twice.

Nothing here is refused. A length that is missing, unparseable or outside the
range is `0.25`: a comfort setting is not worth failing to open seating over.
`progress` is already a fraction of the hold, so a reveal fills over whatever
length is set.

One thing to rely on: **a hold in flight when the length changes is dropped**,
not re-measured. A press that became a claim because the number moved
underneath it is the accident a longer hold exists to prevent.

**A hold is timed from the press itself**, by the kernel's stamp on the event,
not from when danstick got round to reading it. A claim just before can keep
danstick busy for a good part of a second, and a hold that started counting
only afterwards made the next person's `claim` late by that much. So a seat
lands its hold's length after the button went down, whoever claimed just
before; the same holds for a held space bar. The stamp is believed only when
it can be right: one at the epoch, in the future or more than two seconds old
dates the press at the read that found it, and no press is dated before
danstick began watching its pad. **A hold is never shorter than its length.**
A Steam Controller's presses, made by danstick rather than read from the
kernel, were stamped at the epoch and taken as two seconds old, so a first
press was a finished hold.

### `progress`: who is filling, and where they would sit

One event per pad with a hold in flight, every tick:

```json
{"event": "progress", "frac": 0.42, "node": "event9",
 "name": "Xbox Wireless Controller", "player": 2}
```

`frac` is that pad's own fraction of the hold. `node` is the pad, and is the
field to key on: two people pressing at once are two fills, and without it a
front-end sees one fill jumping between two values. `player` is the seat this
hold takes **if it finishes now** -- not a reservation, which is the next
paragraph.

**Seats go in the order the buttons went down**, not the order the pads were
plugged in, and nothing is reserved at press time. So a hold that does not
finish claims nothing, and the seats go to whoever does finish, earliest press
first. Two people hold, the one in front lets go at 80%, and the other takes
seat *one*.

**A release is said out loud**, as a final `frac: 0` for that pad with no
`player`:

```json
{"event": "progress", "frac": 0.0, "node": "event9",
 "name": "Xbox Wireless Controller"}
```

It is sent once, when the fill stops: a button released, or a pad that went
away mid-hold. A hold that *completes* is not a release -- it ends on
`frac: 1.0` and then a `claim`.

**Under Steam Input a controller is still itself.** Steam publishes a pad
(`28de:11ff`, "Microsoft X-Box 360 pad N") for each controller it drives and
for each of danstick's 360 clones. A press on a controller arrives twice, on
its own node and a moment later on Steam's; the `claim` is for the controller's
own node, and Steam's pad for it never fills and is held with the seat, so a
game under Steam does not read that controller twice. A Steam pad repeating a
clone never fills and is never held: it is how a game under Steam reads that
seat. A controller danstick cannot read -- the Deck's own controls in Game
Mode -- sits on its Steam pad.

Two things that do not fill at all, and are deliberate: a pad that already
holds a seat (holding B to block in a fighting game must not reseat anybody),
and a button that was already down when `seating` opened -- the hold begins at
a press the daemon saw, so a button held across the open is ignored until it
is let go and pressed again.

### `state` says whether seating is listening, and for how long

```json
{"event": "state", "...": "...", "seating": true, "hold": 1.5}
```

`seating` is whether an unseated pad holding a button would take a seat right
now; `hold` is how long that takes, in seconds. A front-end that knows both
can stop re-sending `seating` when nothing has changed -- which is worth doing,
since a `seating` whose `hold` differs from the one already set drops every
hold in flight.

### `full`: a hold that finished with nowhere to sit

```json
{"event": "full", "name": "Xbox Wireless Controller", "node": "event9", "seats": 4}
```

Sent when a hold completes and every seat is taken, followed by that pad's
`frac: 0`. Only that pad's hold is dropped: the fifth person at the party
picking up a spare must not cancel the fourth person joining, and the other
fills carry on. The pad is not remembered as having claimed anything, so it
can hold again the moment a seat frees.

Without this a front-end drew a fill that reached the end and then stopped,
with nothing to put on screen.

The same events, in the same shape, come out of an assignment session
(`begin`); there the seat a fill names is the next one that session will hand
out.


danstick's premise is that a program attaches to it and gets stable virtual
gamepads instead of configuring controllers itself. That worked at launch and
not during play: a controller plugged in mid-game produced nothing a running
program could act on, so the only way to pick it up was to quit and start
again.

This is the event that closes that. Receiving one is enough to bind a new pad
live -- no file to read, nothing further to ask danstick, and no need to know how
danstick works.

    python3 tools/padctl.py watch


### Seated on arrival: `arrive`

```json
{"cmd": "seating", "open": true, "players": 4, "arrive": ["Sunshine ", "Wolf "]}
```

A pad that holds no seat and whose name starts with one of `arrive`'s prefixes
takes the lowest free seat as soon as seating watches it, with no hold. Pads
that appear together are seated in node order, so a stream host's virtual pads
keep the order the client sent them in. Their clones use no capture: the pad
is already somebody else's mapping (GOTG streams its client's clones), except
that an unwalked full gamepad on a standard-pad console plays on its own
controls (see "An unwalked full gamepad" below). Other
pads still need a hold. With every seat taken, an arriving pad gets `full` once
and is not offered a seat again until it goes or seating closes. `arrive`
omitted leaves the list as it was, and `[]` clears it.

An arriving pad that has pressed nothing since it took its seat is a client's
pad nobody holds. When every seat is taken and a turned-away arriving pad is
pressed, the silent pad with the lowest seat is unseated and the pressed one
takes that seat. An arriving pad that finds every seat taken is logged as an
error: the client sent more pads than there are seats.

### Seating a pad by its node: `seat_pad`

```json
{"cmd": "seat_pad", "node": "event9"}
```

Seats the unseated pad seating watches at that node in the next free seat, as
a finished hold would, for a menu opened on a pad that holds no seat. With no
such pad: an `error`.

## `pads` follows the room

`{"event": "pads", "count": N}` is sent when a session opens and again
whenever the set of pads in it changes: a controller switched on during the
session is admitted and counted, one switched off is counted out (its claim
kept for its return). A front-end saying "no controllers found -- plug one in"
can stop saying it the moment that is no longer true.

## Shape

```jsonc
{
  "event": "controller",
  "action": "added",          // added | removed | unconfigured
  "player": 2,                // the slot that changed; 0 when unconfigured
  "changed": { /* one entry, below */ },
  "roster":  [ /* every attached player, by player number */ ],
  "scope":   {"console": "n64", "game": "..."},
  "build":   "/nix/store/...",
  "reason":  "unreadable"      // only on unconfigured

}
```

`changed` and each element of `roster`:

```jsonc
{
  "player": 2,
  "controller": {
    "name": "Nintendo Switch Pro Controller",
    "vid": "057e", "pid": "2009",
    "path": "/dev/input/event9",
    "phys": "usb-0000:08:00.1-4/input0", "uniq": "...",
    "signature": "057e:2009:Nintendo Switch Pro Controller",
    "configured": true,
    "visible": false
  },
  "virtual": {
    "name": "danstick Player 2",
    "node": "/dev/input/event92",
    "phys": "danstick/p2",
    "vid": "057e", "pid": "2009", "bustype": 3,
    "guid": "030089a67e0500000920000001000000",
    "identity_mode": "mirror"
  },
  "sdl_mapping": "030089a6...,danstick Player 2,a:b0,..."
}
```

## The three actions

| action | meaning | `virtual` present |
|---|---|---|
| `added` | live now; danstick is republishing it | yes |
| `removed` | was live, has gone. Its slot is **kept** | yes |
| `unconfigured` | arrived, but no mapping has ever been recorded for this model, so there is nothing to bind | no |

`unconfigured` is announced rather than passed over because "a controller
lights up and does nothing" is the situation a user most needs told. Setup for
it is offered separately, and only once a game is not running.

It carries a `reason`:

| reason | meaning |
|---|---|
| `unmapped` | nobody has ever mapped this model |
| `unreadable` | it has a mapping, but its device node could not be opened |

`unreadable` is worth telling a user about differently: it usually means a
permission, not a missing configuration, and no amount of running setup will
fix it.

## A node exists before it is readable

Worth knowing if you write something similar. udev applies the `uaccess` ACL
that grants the logged-in user access *after* the device node appears, and
danstick looks the moment `/dev/input` changes -- so the first open of a freshly
plugged controller can fail with `EACCES` and succeed a fraction of a second
later. This was not theoretical; it was hit against a live daemon the first
time this path ran for real.

danstick retries for about five seconds before giving up, and a controller that
is unplugged and plugged in again always gets a fresh set of attempts. The
consequence for a consumer is that an `added` event may arrive a few hundred
milliseconds after the device node does.

## Things worth knowing before you consume it

**Every event carries the whole roster.** A consumer that connected a moment
ago, or that was busy, can apply the latest message it holds and be correct.
There is no log to replay and no way to end up subtly out of step. The cost is
a larger message on a socket that carries a few per hour.

**A slot is not freed when its controller leaves.** A Bluetooth pad that drops
for four seconds and returns comes back as the same player. Freeing the slot is
how a four-player game becomes a three-player game with everyone shifted up
one. A new controller takes the lowest *never-used* slot, so an arrival after a
departure fills the hole rather than opening a slot beyond the live pads.

**`virtual.vid`/`pid` are not always the hardware's.** By default the clone
*mirrors* the controller, so they match; under `DANSTICK_PAD_IDENTITY=danstick`
they are `1209:0001` on `BUS_VIRTUAL`; under `DANSTICK_PAD_IDENTITY=xbox360`
every clone is a wired Xbox 360 pad, `045e:028e` version `0x0110` with the
layout `xpad` gives it, so every SDL program maps it from the database it was
built with and needs no mapping handed to it. The source's inputs are
translated onto that layout through its stored capture (or code for code for
a pad that follows the kernel's convention); a control the source lacks is
never pressed. Two clones share one GUID under it -- SDL tells them apart by
index, ares by slot; Ryujinx, which blanks the name CRC,
cannot, and is the one consumer this identity does not suit.
`DANSTICK_PAD_IDENTITY=xbox360-numbered` is the same pad with the player number
in its version (`0x0001` for player 1, and so on), so every clone has a GUID of
its own and Ryujinx tells them apart too. SDL finds its mapping all the same:
when no database entry has the exact version it matches one with the version
set aside. `identity_mode` says which is in force. Match on `guid`, which is
computed from it.

**`controller.visible` is false for a hidden pad.** `danstick hide`'s udev
rules clear `ID_INPUT_JOYSTICK` on the physical pads, so a program enumerating
joysticks sees only the clones. `list --json` carries the same field.

**`sdl_mapping` is scoped.** `scope` says which console and game it was
resolved for. A consumer caching it needs that, or it applies N64 bindings to
a SNES game and nothing says why the buttons moved.

**`signature`, not `name`, identifies a controller.** Two identical pads share
a name.

## Turning it off

`DANSTICK_NO_AUTOATTACH=1` keeps the announcements but stops danstick claiming a
player slot for an arriving controller -- for a caller that wants to decide the
roster itself and treat danstick purely as a source of events.

`DANSTICK_NO_AUTOSETUP=1` is separate and older: it suppresses the setup screen,
not these events.

## Guarantees

* The clone's device node exists before the event naming it is sent.
* `guid` is computed from the `vid`/`pid`/`bustype` printed beside it, never
  re-derived, so the two cannot disagree.
* Nothing is announced while the setup screen is open; that session owns every
  pad and is about to rewrite the roster.
* A failed republish is not fatal and produces no `added` event.
* A seat's `state` is sent before its consumers' files are written, and its
  `added` event after them: `added` is the one to wait for before reading
  a file danstick writes.

All of these are checked by `tests/check_controller_events.py`.

## The `finish` event, and a rebind that keeps what it has

The mapping wizard has three meanings for the A/South button, told apart by how
long it is held:

| gesture | seconds | meaning |
|---|---|---|
| tap | < 0.8 | bind the current control |
| short hold | 0.8 | skip the current control (`SKIP_HOLD_SECONDS`) |
| long hold | 2.0 | finish: end the run and keep what is bound (`FINISH_HOLD_SECONDS`) |

The long hold emits a `finish` event as it fills, so a front-end can draw it as
a ring filling beside the progress bar:

```json
{"event": "finish", "player": 1, "frac": 0.42}
```

`frac` runs 0 to 1. It reaches `1.0` once, when the run ends, and then a
`mapping` with `"done": true, "stored": true` follows. Releasing the button
before the tier resets `frac` to `0`. The gesture is the daemon's, not a
key: no button leaves the wizard from a keyboard the person at the television
does not have.

A run does **not** start empty. It is seeded from the capture already stored
for that pad and scope, so a partial remap followed by an early finish leaves
a whole mapping: the controls not touched keep their stored bindings.
`forget` is still the way to start from nothing.

**One input may drive several controls.** A press an earlier control already
holds -- in this run, or stored -- is taken for the current one as well, and
the `mapping` event for the step after names that other control in
`conflict`, so a front-end can say "also A" beside it. The clone presses both
from the one input. To have the old refusal, where the step
waits for a different input and `conflict` names the holder while it waits,
send `"strict": true` on `map` or `bind`.

**An axis answers a step only by leaving rest.** Rest is the axis's calibrated
centre when the pad has been calibrated, not wherever it sat when the pad was
opened, and an axis still away from rest when a step begins -- a thumb on the
stick, a trigger held through the last capture -- answers nothing until it has
gone back. A stick answers a shoulder or trigger step only pushed to its stop,
as it answers a face button: resting a thumb on it crosses a trigger's
threshold without meaning to.

**A console's walk is that console's.** The first walk of the generic layout
becomes the pad's default (`""`) whatever scope it was filed under; a walk of a
console's layout never does, because a console's L can be the pad's trigger.
With no default, a console nobody walked falls through to the pad's own
mapping (SDL's, or the guess). A default walked as a console's layout in a
profile from before `"seeding": "generic"` was written is dropped when the
profile is read, whatever it binds: danstick only ever made one as a copy of
that console's walk. A profile from before scopes whose one walk was a
console's is filed under that console.

**An unwalked full gamepad plays a standard-pad console as itself.** When the
console in play is laid out like the standard gamepad -- `xboxseries`, and
`generic`, the pad a port is played as -- and the pad has nothing stored under
any scope the clone reads (the game, the console, the default; a thin walk
counts as stored), a pad whose own controls cover A, B, X, Y, both shoulders,
both triggers, both sticks, the d-pad, Back and Start is driven by those own
controls, in its clone and its SDL line, as if walked with them. This holds
for a pad seated on arrival too, which is otherwise driven by no capture
(danstick#73: a Sunshine pad seated for GTA VI was heard by nothing). Every
other console waits for a walk as before. `state.players[].own_controls` is
`true` for such a seat and absent otherwise, and the `bindings` event for
the scope in play carries `"own_controls": true` with `"walked": false` and
the console's scope. `configured` and `mappings` are unchanged: nothing was
recorded.

**The generic walk ends with both sticks.** After the buttons it asks the eight
stick halves, `leftstick_up` to `rightstick_right`, each a push to the stop. A
stick walked as the two halves of one axis keeps its analogue range on the
clone and in SDL. A stick skipped is left to the pad's own codes: the clone
carries the left stick across, and the right where no walk names it and
`ABS_RX` and `ABS_RY` rest centred, since an adapter's `ABS_RX` resting at an
end is its trigger. The
pad's own controls (`focus`, `native`) carry both the same way, so a pad
walked before the generic layout had sticks is heard on both.

**The `xboxseries` walk asks for everything on the pad.** After the generic
walk's buttons and sticks it asks `guide`, `misc1` (Share), and the stick
clicks `leftstick` and `rightstick`; these four are controls like any other
for `bind`, `forget` and SDL's mapping. A 360 clone drives the clicks and
`guide` from a walk that names them, and carries the pad's own codes across
where it does not. A 360 pad has no Share, so a 360 clone says nothing for
`misc1`, and RetroArch has no key for it unless the layout names one. An Xbox
pad's own walk stays the generic one; only a console that asks gets this.

**The `ps4` walk asks for the same, plus the touchpad.** Its labels are the
PlayStation's own (Cross, Circle, Square, Triangle, Share / Create, Options,
PS button), `misc1` is the DualSense's mute, and `touchpad` is the pad pressed
as a button. A 360 clone and RetroArch say nothing for `touchpad`, as for
`misc1`.

**Back buttons: `paddle1` to `paddle4`, and the `steam` walk.** SDL's paddles
are controls 28 to 31: on a Steam Deck `paddle1` is R4, `paddle2` L4,
`paddle3` R5 and `paddle4` L5. hid-steam reports them on the grip codes
`0x224`..`0x227`, and a pad with those codes has them in its guessed SDL line,
named as SDL names them. The `steam` layout is a Deck's or Steam Controller's
own walk: everything the `xboxseries` walk asks, under the Deck's labels, then
L4, R4, L5 and R5. A 360 clone and RetroArch say nothing for a paddle, so one
does something in a game when it is **a second input** for a control the game
has (`bind` with `add`): "R4 also presses A". A mirror clone carries the
paddle's own code across as well.

## Mapping, choosing a layout, and calibrating without a session

`map`, `choose_layout`, `choose_scope`, `map_for_game` and `calibrate` are legal
with **no session open**. They grab only the named player's pad for the run and
release it when the run ends; everyone else keeps playing, their controllers
never stopped. The events are unchanged: the same `mapping` steps, the same
`conflict`, the same `layout_choice`, the same `calibration`, the same `done`.

When a session is open these commands still use it, as before. `begin` remains
the way to reassign seats for the whole room, which is a session because it
grabs every pad.

**One pad this cannot grab.** A triton pad (the 2026 Steam Controller, driven
through the puck) cannot be grabbed at all -- `Source::grab` is a no-op for it.
Its presses therefore reach whatever has focus during a run, in addition to the
wizard. A front-end should ignore that pad's own SDL events while its rebind is
open. Every other pad is grabbed for the duration and reaches only the wizard.

## Seats belong to the session: `unseat`, `--fresh`, `--follow`

A seat is something taken in front of the screen about to be used, not
something the machine remembers you having. Three pieces make that true, each
useful on its own.

**Unseat, by command.**

```json
{"cmd": "unseat"}
{"cmd": "unseat", "player": 2}
```

Drops that seat -- every seat, with no player named. The clone stops, the pad
is released, consumers are rewritten for the seats that remain (files
naming nobody, when nobody is left), and the seat is gone from
`assignments.json`, so a restart does not bring it back. A `controller` event
with `action: "removed"` and `reason: "unseated"` is emitted per pad, then
`state`. Seating is left exactly as it was: with it open, the next hold takes
the freed seat straight back, because that is the next thing that happens. A
seat whose controller is merely *away* is dropped the same way.

Refused, with an `error`, while a session is open (`cancel` it first), while a
controller is being set up, and for a seat nobody holds.

**Start unseated.** `danstick serve --fresh`, or `DANSTICK_NO_RESTORE=1`, skips
restoring saved seats. Profiles, calibrations and mappings are the
controller's and follow it; only the seats are forgotten. The file itself is
left alone until the first seat taken in the new session overwrites it, so a
plain `serve` after a `--fresh` one that seated nobody still restores what was
there before.

**Follow a pid.** `danstick serve --follow <pid>` exits, releasing everything --
seating closed, clones stopped, socket removed -- once that pid is gone. It is
polled four times a second, since `PR_SET_PDEATHSIG` does not survive the
reparenting `ensure-daemon` does. A pid already gone at startup ends the daemon
at once. `state` carries the pid as `following` (`null` otherwise). Until the
pid goes, nothing changes: seating stays open after the last client
disconnects, as before, so a second player still turns up mid-game.

**From a front-end.** `danstick ensure-daemon --fresh --follow $$` is the whole
integration, from the picker and from the launcher alike. A lifetime flag
names a session: a running daemon that already follows that pid is left alone
(the picker's daemon survives the `execvp` into the game, seats and all), and
one that belongs to another session -- or to none, outliving everything with
seats restored -- is replaced. `--check` reports that as a discrepancy and
changes nothing. Without either flag `ensure-daemon` behaves as it always has.

## The keyboard as a player: `seat_keyboard`

```json
{"cmd": "seat_keyboard"}
```

Seats the keyboard as the next free player. Nothing is grabbed -- the keyboard
stays the compositor's and the game's. What changes is every emulator's
configuration: player N is now the emulator's own keyboard device, in the
emulator's own default keys where it has them and danstick's where it does not
(`docs/EMULATORS.md`, "The keyboard"). A `claim` goes out first:

```json
{"event": "claim", "player": 1, "name": "Keyboard and Mouse", "node": "", "icon": "keyboard-mouse", "configured": true}
```

then `state`, whose `players[]` entry for the seat is
`{"player": 1, "name": "Keyboard and Mouse", "icon": "keyboard-mouse",
"configured": true, "published": false, "keyboard": true, "mouse": true}`.
A pad seated after it takes the seat after: keyboard first then pad gives
player 1 keyboard, player 2 pad, carried into ports that number by device
(ares) as well as by seat.

**The seat is both devices.** The person at the keyboard has the mouse under
their other hand, and some games want it -- a PC port's camera, Dolphin's
Wii pointer, the N64 and SNES mice in ares. So the seat is named for both, and the mouse is bound to that
player wherever an emulator has a pointer for a port (`docs/EMULATORS.md`,
"The keyboard"). `keyboard` and `mouse` are both true on it; either one
tells a front-end this seat has no pad behind it. Nothing is grabbed: the
mouse stays the compositor's, exactly as the keyboard does.

**A held space bar does the same thing, from anywhere.** While seating is
open and the keyboard has no seat yet, danstick reads every keyboard on the
machine and times a held `KEY_SPACE` for the same `hold` the pads use. A
front-end no longer has to time it, and no longer has to be the thing with
focus: the picker has `execvp`'d into the game by the time somebody wants to
join, and there is nothing of GOTG left listening.

It is reported exactly as a pad's hold is, so an overlay can draw the
keyboard arriving without knowing it is not a pad:

```json
{"event": "progress", "frac": 0.4, "name": "Keyboard and Mouse", "node": "", "player": 1}
```

then `frac: 0` with no `player` if it is let go early, and the `claim`
and `state` above when it runs its length. The `node` is empty: the seat has
no device of its own, and a front-end keying a fill by node and falling back
to name draws it as the keyboard.

**Read, never grabbed.** The space bar reaches the game too, so a character
may jump while somebody joins. That is deliberate: grabbing the keyboard
would take it from the game and from the desktop, which is worse than a
stray jump. Only `KEY_SPACE` is looked at, so typing cannot take a seat.
A pad's own keyboards -- a Steam Controller in lizard mode publishes four --
are left out of this: danstick already grabs those beside the pad, and reading
them here would let a trackpad click bound to space seat "the keyboard".
A press already down on one when its pad turns up is forgotten with it: the
key-up will never be read, and a Puck join once seated its own lizard keyboard
as the next player that way (danstick#60). A pad's own nodes are those on its
`uniq`, Valve's beside a Valve pad, and, for a hidraw pad, those on its USB
device.

**The seat names what took it.** A hold's `claim` and the seat's `state`
entry carry `keyboards`, the `eventN` node(s) whose space bar ran the hold
(`"keyboards": ["event5"]`); a seat taken by `seat_keyboard` has none and
leaves the field out of `state`.

**`DANSTICK_NO_KEYBOARD_HOLD=1` turns it off**, and `seat_keyboard` still
works over the socket. Worth knowing before you decide:

- danstick holds a read-only fd on every keyboard while it is listening, and
  it is listening for as long as seating is open -- which, for GOTG, is the
  whole game. No keystroke is stored, logged or sent anywhere: the only
  thing looked at is `KEY_SPACE`, and the only thing on the socket is the
  `frac` above. A client does learn when the space bar goes down and up,
  to about 20ms.
- anything that can put a space bar into evdev can take a seat, a
  remote-input daemon included -- Sunshine, Input Leap, `ydotool` all
  publish keyboards indistinguishable from the desk's. This is the trust
  danstick already places in pads, said out loud.
- a space bar already held when danstick starts reading is invisible until it
  is let go and pressed again. Linux reports edges from the moment a reader
  opens the node, and danstick deliberately does not ask the kernel what is
  already down -- the same reason a pad held before seating opened does not
  claim.

Refused, with an `error`, while a session is open, when the keyboard already
holds a seat, and when every seat is taken. A keyboard that has a seat is no
longer read at all, so it types into the game as it always did. `unseat` and `unseat` with its
player drop it like any seat; `--fresh` forgets it; `--follow` ends with it.
`seating` ignores it and is not closed by it.

**Unseated, the keyboard is still somewhere.** With no seat of its own it
sits on the first port after the pads, which is where the emulators that
have a keyboard default would have put it anyway, moved off a port a pad
holds. Seating it pins it to a seat ahead of pads seated later; that is the
difference.

## A seated pad's keyboard and mouse are held too

A Steam Controller in lizard mode is four keyboards and four mice; an Xbox pad
over Bluetooth carries a `Keyboard` and a `Mouse` node beside its joystick.
While a pad is seated, or seating is listening to it, danstick grabs those
siblings as well, and releases them with the seat, so a Share button cannot
type into the game and a trackpad cannot move the desktop pointer behind it.
A front-end that was holding them itself in the picker can stop.

## `input`: what is under the thumb while the wizard runs

During a mapping run danstick holds the pad and holds back its clone, so the
front-end's SDL sees nothing from it. This is the window: one event per raw
input on the pad being mapped, sent whether or not it binds anything.

```json
{"event": "input", "player": 1, "kind": "button", "index": 3, "value": 1}
{"event": "input", "player": 1, "kind": "hat", "index": 0, "value": 1}
{"event": "input", "player": 1, "kind": "axis", "index": 2, "value": 0.95}
```

`kind` and `index` are the same triple a profile's binding uses, so the table
a front-end already has names it. `value` is `1`/`0` for a button, a
direction bit for a hat (`1` up, `2` right, `4` down, `8` left, `0` centred),
and `-1..1` for an axis, rounded to twentieths; the same event is never sent
twice in a row, so a resting stick is one event, not a stream. Only the pad
under the wizard reports, and only while it runs.

## `bind`: one control, and a second input for it

```json
{"cmd": "bind", "player": 1, "control": "righttrigger"}
{"cmd": "bind", "player": 1, "control": "righttrigger", "scope": "console:gamecube", "add": true}
```

Captures the next press onto one control, rather than walking the whole
wizard for it. The events are the wizard's, for one step: a `mapping` naming
that control, then `mapping` with `done` when the press lands. Everything
else the pad has bound is left alone -- the run is seeded from what is
stored, so the other controls keep their inputs.

Without `add` the press replaces that control's binding. With `add` it
becomes a **second input for the same control**: both work, and the control
is down while either is. A control's first input is always its binding,
whatever `add` says. Refused with an `error` for a control the layout does
not have, and for a name no control answers to.

The pad's own layout is used, so the front-end does not have to know it.
Legal with no session open, like `map`; it opens only that player's pad.
`"strict": true` refuses an input another control holds, as `map` does.

**On disk.** A control with one input is the object it always was; a control
with more is a list whose first entry is that same object:

```json
"righttrigger": [
  {"kind": "button", "index": 5},
  {"kind": "axis", "index": 5, "value": 1}
]
```

Everything downstream reads the first entry and is unchanged -- the SDL line,
every emulator's config -- because the virtual pad still has one button for
that control. A file with no second inputs is byte-for-byte what it was, so
a rollback keeps working. Re-running the wizard keeps a control's second
inputs, unless the new capture gave that input to some control as a first.

The `mapping` that ends a run (`"done": true`) carries `input`: the back button
the press was (`"paddle1"`), or `""` for any other input or a run that stored
nothing. A front-end names a second input with it -- "A + R4" -- without
knowing the pad's button numbering.

## `forget`: one control's inputs, or one scope's walk

```json
{"cmd": "forget", "player": 1, "scope": "console:xboxseries", "control": "a"}
{"cmd": "forget", "player": 1, "scope": "game:env-n64-usa_donkey_kong_64"}
```

With `control`, that control's stored inputs under `scope` go, second inputs
included, and it resolves as it would with nothing stored there: the next
scope down, then the pad's own. Without it, the pad's whole walk under `scope`
goes. `""` is the default scope. Legal with no session open; no pad is grabbed
and no picker opens. The clone is driven again from what is left and the
answer is `state`. An `error` for an unseated player, a name no control
answers to, or nothing stored there. Unlike `forget_pad`, every other scope
is left alone.

## Seats that exist before the people do: `reserve`

```json
{"cmd": "reserve", "players": 4}
```

A launch is handed the `/dev/input` it starts with (`danstick-rs exec` binds
every node present and covers the raw pads), and nothing can be added to that
namespace afterwards. So a clone published *after* the game starts does not
exist for it: somebody joining mid-play reaches nothing however well the seat
is claimed. `reserve` publishes a clone per seat the launch allows, before it
starts, so all of them are bound. Taking one keeps that exact device -- same
node, same SDL instance id -- rather than replacing it.

The reply is a `state` carrying the seats nobody has taken yet:

```json
{"event": "state", "...": "...", "reserved": [
  {"player": 2, "node": "/dev/input/event21",
   "name": "danstick Player 2", "guid": "0300000005ac0000c405000000000000"}
]}
```

`name` and `guid` are what SDL will report, so ports 2-4 can be bound in an
emulator's config at launch rather than only the seats already taken. A seat
leaves `reserved` when somebody claims it; the device does not change.

danstick writes the reserved seats into everything it writes: the SDL
database and `env.sh`, and Cemu, Dolphin, ares, Ryujinx and RetroArch.

**`players: 0` gives them all back**, which is how a launch ends. Reserved
seats are also adopted by a rebuild, so restoring or accepting a session does
not strand a game bound to them.

Two things to know:

* **It needs a 360 identity** (`DANSTICK_PAD_IDENTITY=xbox360` or
  `xbox360-numbered`, or `identity` below). A reserved clone's layout has to be known before its pad
  is, and only that identity's is; `mirror` takes the layout from the pad
  behind the clone, which nobody has picked up yet. Asked for under another
  identity, `reserve` answers with an `error` and changes nothing.
* **Reserve before the launch, not after.** The nodes have to be there when
  `exec` builds its bind plan.

An empty seat is a connected pad that sends nothing, which is what an empty
seat is. It starts sending when somebody takes it.

**One edge, said out loud rather than found later.** `unseat` on a seat that
was reserved destroys that clone like any other, and a clone published after
the launch started is outside its `/dev/input` -- so a player leaving mid-game
takes the seat with them and nobody can take it for the rest of that game.
Joining works; leaving and being replaced does not. Fixed slots (below) are
the answer when a seat has to survive its player: there a leave keeps the
clone where it was.

### From the launch itself: `danstick-rs exec --reserve N`

```sh
danstick-rs exec --reserve 4 -- dolphin-emu -e game.rvz
danstick-rs exec --reserve 4 --console gamecube --game gamecube/melee -- dolphin-emu -e game.rvz
```

The one step that knows when the bind plan is built is `exec`, so it can do
all of the above itself. Before it reads `env.sh` or looks at `/dev/input` it
makes seats 1 to N exist -- the seated ones as they are, the rest reserved --
switching the daemon to the 360 identity first if it publishes neither 360
identity. Then
it runs the game as it always did. When the game exits, `exec` gives back
what it took: the reservation goes back to what it was, and the identity to
the one it found. A launcher needs nothing else; `--reserve` only ever touches
the daemon already running, and with none running the game still starts,
with a warning, just without the extra seats. Past sixteen it asks for
sixteen, danstick's limit (`slots::MAX_COUNT`).

If `exec` is killed rather than let finish it cannot give anything back; a
daemon started with `--follow` ends with the session anyway, and otherwise
`{"cmd": "reserve", "players": 0}` and `identity` put it right.

## What is being played: `scope`

```json
{"cmd": "scope", "console": "n64", "game": "n64/dk64"}
{"cmd": "scope", "console": "n64", "game": "n64/dk64", "lease": true}
{"cmd": "scope"}
```

Every clone is driven by a walk: the most specific scope stored for what is
being played -- `game:<console>/<key>`, then `console:<id>`, then the
default, as `Profile::resolve` chooses. Until told, a daemon plays nothing
in particular and every clone follows the default; it does not fall back to a
game played before. `scope` says what is being played; each seated pad's clone is
driven from that scope's walk **at the node it already has**, letting go of
whatever the old walk held, so a game mid-read keeps its device. Both fields
optional; sending neither is the default again. The consumers' files are
written for the same scope. A name with a control character in it, or over
256 bytes, is refused with an `error`: it is written into the files.

With `lease` the scope lasts as long as the connection that set it: when
that client goes, what it found in play is put back, so a launch killed
mid-game takes its scope away with it. Leases nest -- a second launch over
the first hands back to the first when it ends, and the first to what it
found -- and a plain `scope` from anybody else sets what every lease after
it will put back.

`state` carries it back:

```json
{"event": "state", "...": "...", "scope": {"console": "n64", "game": "n64/dk64"}}
```

A `map` or `bind` that stores changes that player's clone the same way when
it finishes, so a rebind in the middle of a game changes the game's controls
without a relaunch, whether or not the scope walked is the one in play: the
clone is driven from whatever resolves for it now.

`danstick-rs exec --console ID [--game KEY]` leases it for a launch, on a
connection it holds until the game ends, beside `--reserve`.

**A lease is what "a game is running" means.** While any client holds one,
a newly plugged controller is announced but the setup screen is not opened
for it (`DANSTICK_NO_AUTOSETUP` is the other way to stop that).

**A game named is a game played.** A `scope` naming both a console and a
game puts that game at the front of `lastgame.json`, the recently played list
`choose_scope` offers (five at most). A lease handing back what it found on
disconnect does not count. The title is kept if the key was already listed,
and is empty otherwise, so the picker shows the key.

## A menu holds one player: `focus`

```json
{"cmd": "focus", "player": 2}
{"cmd": "focus", "player": 2, "open": false}
```

A menu over the game -- GOTG's overlay -- needs one player's presses to reach
it and **not the game**: A on "exit" must not also jump. `focus` holds that
player's pad back from its clone, which goes to rest (every button up, the
sticks centred, as a `stay` leave leaves it) and stays there; everyone else
plays on. While held, each change on the pad is said as a control -- **the
pad's own control**, not the game's walk: `a` is the bottom face button and
`leftshoulder` the left bumper on every pad, by the pad's generic walk where
it has one and else by the kernel's gamepad convention. UI is the pad's own;
a walk for a game changes the game's controls only, so a rebind that moves
A in the game does not move the menu's A. A front-end that wants its own
level of controls names it: `"scope": "level:ui"` hears the pad through the
walk stored under that scope (`map` with the same `scope` makes one), and a
pad with no walk there is heard as its own. Levels are scopes; a project
keeps as many as it likes, and the clone follows the one in play:

```json
{"event": "focus", "player": 2, "control": "a", "down": true}
{"event": "focus", "player": 2, "control": "dpdown", "down": false}
{"event": "focus", "player": 2, "stick": "left", "x": 0.0, "y": -0.9}
```

Controls carry SDL's names, as `map` and `captured` use them, `guide`,
`leftstick` and `rightstick` included; a trigger is `down` past half its
travel; a d-pad direction let go is said down `false`, and a stick as both
its axes, -1 to 1, whenever either moves. A control is said once per change.

`open: false` closes it, and so does the connection that opened it going
away, so an overlay that dies cannot leave a player dead in the game. The
clone resumes from the pad's next change: a button still held when the menu
closes is not pressed into the game. `state` carries `"focus": 2` while one
is open and no `focus` at all otherwise. A `map` or `bind` on the focused
player hears the pad for its run and hands it back to the focus when it
ends. Refused with an `error` for a player with no published clone, and while
a session is open. One player is focused at a time; opening on another moves
it.

## Every pad's own controls, for a chord: `native`

```json
{"cmd": "native"}
{"cmd": "native", "open": false}
```

The overlay has to see a chord start on any pad while everybody is playing:
L + R + A held to open its menu. `native` says, for every seated pad, each
change of a few of the pad's own controls -- `a`, `b`, `start`, `back`,
`leftshoulder`, `rightshoulder`, and the triggers past half their travel,
for a pad whose shoulders are triggers -- by the same names and the same
rule as `focus`, through the same optional `scope`, holding nobody:

```json
{"event": "native", "player": 2, "control": "leftshoulder", "down": true}
```

The game keeps getting every press exactly as it does; this only lets a
client watch. It lasts as long as the connection that opened it, or until
`open: false`, and `state` carries `"native": true` while it does. One
watcher at a time; opening again moves it.

## A seat the game does not hear: `port`

```json
{"cmd": "port", "player": 3, "open": false}
{"cmd": "port", "player": 3, "open": true}
```

The overlay decides, per seat, whether the game hears that controller: off
while its player is in the menu, and off or on from the menu for anybody
else -- a controller left on the sofa, a younger sibling's pad during a
boss. **Off** rests the clone (as a `stay` leave does) without touching the
seat, pad or node, so the game still has player 3, who does nothing;
`native` and `focus` keep hearing the pad as usual, and a focus closing
leaves the seat off. **On** resumes the clone from the pad's next change, as
`focus` does. Any number of seats may be off at once, each switched on its
own.

A connection's death switches its off seats on again, as `focus`'s does;
of two connections that switched one seat off, the first holds it. The
switch follows the seat: a `move` carries it with the pad, an unseat or a
new roster clears it, and a pad that reconnects into its seat stays off. `state` lists off seats as `"ports_off": [3]`, omitted when none
are. Refused with an `error` for a seat outside the slots, one with nobody
in it, or while a session is open.

## A seat whose pad does not rumble: `rumble`

```json
{"cmd": "rumble", "player": 2, "on": false}
{"cmd": "rumble", "player": 2, "on": true}
```

Switches the game's rumble off or on for one seat; `on` left out is `true`.
**Off** stops whatever is playing on the seat's pad at once, and from then on
the game's effects are still taken, kept and played without an error, but
nothing reaches the pad. **On** plays the game's next play; an effect started
while the seat was off stays silent until the game plays it again.

The switch belongs to the seat, not to a pad or a connection: it survives the
pad leaving and reconnecting, an unseat, a `move` into or out of the seat, a
new roster, and the connection that sent it going away. Only a daemon that
starts again starts with every seat on. `state` lists off seats as
`"rumble_off": [2]`, omitted when none are. Refused with an `error` for a seat
outside the slots; an empty seat may be switched. An older daemon answers
`unknown command "rumble"`.

## What a flood cost: `flood` in `state`

Each stream has a stated policy for when it arrives faster than it can leave
(`danstick-core/src/flood.rs`):

| Class | Carries | Policy |
|---|---|---|
| Press | buttons, d-pad | Never merged or dropped, in order. A press leaves at once, with the sticks' newest positions in its frame. |
| Position | sticks, triggers | One slot per control, newest wins. Sent at once after a quiet 10 ms, otherwise at most every 10 ms. The kernel's fuzz is the only threshold. |
| Motion | gyro, accelerometer | At most one DSU sample per 3 ms of the pad's clock; samples in between are summed, so rate × time at the client is the pad's rotation. |
| Output | rumble | A writer thread per pad holding the newest request, written at most every 20 ms. A game's upload is answered before the pad has it. |

`state` carries what that has cost each seat, by player, leaving out seats
that lost nothing (and the key itself when none did):

```json
"flood": {"1": {"positions_replaced": 5312, "positions_stale": 0,
                "motion_summed": 1332, "output_replaced": 97, "clone_dropped": 0}}
```

`positions_replaced`: values a newer one replaced before the clone got them
(`positions_stale`: those already older than 40 ms). `motion_summed`: samples
folded into a later one. `output_replaced`: rumble requests a newer one
replaced before the pad was written. `clone_dropped`: frames the clone
refused. The counts start at zero when the seat is taken and only grow.

## Every seat at rest: `hold`

```json
{"cmd": "hold"}
{"cmd": "hold", "open": false}
```

Steam's overlay on a Deck takes the same presses the game would: with it up,
every seat's clone rests (as a seat switched off by `port` does) and stays
there until the hold is let go. Seats, pads and nodes are untouched, seating
stays open, and a seat taken under the hold is held too; `native` and `focus`
keep hearing the pads as usual. `open: false` lets every clone resume from its
pad's next change, so a button still held as the overlay closes is not
pressed into the game; seats switched off by `port` stay off.

The connection that opened it going away lets it go, as `focus`'s does; of
two connections that ask, the first holds it. `state` carries `"held": true`
while it is on and no `held` at all otherwise -- not `hold`, which is
seating's hold length in seconds. Refused with an `error` while a session is
open. An older daemon answers `unknown command "hold"`.

## A controller in another seat: `move`

```json
{"cmd": "move", "player": 1, "to": 3}
```

The pad in seat 1 is in seat 3 afterwards. If somebody sat in seat 3 they
are in seat 1 now -- a swap, so nobody is dropped; an empty seat 3 leaves
seat 1 empty. **Under fixed slots the clones stay where they are**: seat 3's
node, the one a game opened as player 3, is driven by the moved pad from
here on, let go (at rest) first, and nothing is made or destroyed, so a
running game sees the controls change hands and never a device come or go.
Under on-demand slots the clones are made again, as any rebuild makes them.
Each pad keeps what is its own -- its walk, its tuning, a `focus` on it --
in its new seat; the keyboard's seat moves like any other. One `state`
follows, with the new seats. Refused with an `error` for a seat outside the
slots, a `player` nobody is in, a session open or a controller being set up.

## Changing identity without losing anybody: `identity`

```json
{"cmd": "identity", "mode": "xbox360"}
```

`mirror`, `danstick`, `xbox360` or `xbox360-numbered`, as `DANSTICK_PAD_IDENTITY`
names them. Every
clone is made again under the new identity and **every seat is kept**: the
same players, the same pads, still published. A front-end sees one `state`,
with the new `identity` and the same `players[]`; an unknown mode is an
`error`, and asking for the identity already in use changes nothing but
still answers with `state`. Refused while a session is open.

The clones are new devices at new nodes, so do this before a launch rather
than during one: a game that already has a clone open keeps the old device,
which no longer sends anything. Switching to `mirror` or `danstick` gives back
any reserved seats, since only a 360 identity can have them.

**`ensure-daemon` compares identities.** It replaces a running daemon whose
`identity` differs from the one it would start, so an `ensure-daemon` run
while a launch has borrowed the 360 identity -- from an environment without
`DANSTICK_PAD_IDENTITY=xbox360` -- replaces the daemon and ends every seat. Run
it before the launch, or with the same identity the launch uses.

## Slots that stand before anybody sits in them: `slots`

```json
{"cmd": "slots", "mode": "fixed", "count": 4, "on_leave": "stay", "layout": "position"}
```

Every field is optional; one left out keeps what is in force. The same
settings are read at startup from `DANSTICK_SLOTS`, `DANSTICK_SLOT_COUNT`,
`DANSTICK_ON_LEAVE` and `DANSTICK_LAYOUT`, and `serve` takes them as `--slots`,
`--slot-count`, `--on-leave` and `--layout`.

| Setting | Default | Alternatives |
|---|---|---|
| `mode` | `on-demand`: a clone per claim, made when the seat is taken (everything above) | `fixed`: `count` clones made when the daemon starts, kept for its whole life |
| `count` | 4 | 1 to 16 |
| `on_leave` | `stay`: the slot's clone stays at its node and goes quiet; the next hold may take it | `destroy`: the clone goes, and the slot is made again at a new node |
| `layout` | `position`: the bottom face button is the 360's A, whatever it is labelled | `label`: the button labelled A is the 360's A, wherever it sits |

**`layout` applies to any 360 clone**, fixed or on demand, and to nothing
under `mirror` or `danstick`, which copy the pad as it is. A pad's labels are
its capture's layout, or else the console its icon names; a Switch, SNES or
Wii U layout swaps A with B and X with Y, and a layout whose labels are not
the 360's letters -- PlayStation's symbols, Genesis's C -- keeps position,
since there is no label to keep. GameCube's letters already sit where the
360's do. Changing `layout` drives every seated clone again at the same node.

**In `fixed` mode an empty slot is a connected pad that sends nothing.** They
are listed in `state`'s `reserved[]` exactly as reserved seats are, with the
node, name and GUID a game will see, and seated players in `players[]`. A
claim fills the lowest free slot and drives that slot's clone -- the device
that was already there, at the same node -- and a leave under `stay` puts it
back, every button up and every stick at rest. A rebuild keeps every slot's
node too: unseating player 2 no longer makes player 1's clone again. So an
emulator is bound once, to `danstick Player 1..N`, and a controller picked up
mid-game reaches it. `exec` needs no `--reserve` then; asked for no more seats
than the slots, it leaves the daemon alone, and a `reserve` never takes the
slots away.

**A fixed slot is a 360 pad.** Its layout has to be known before its pad is,
so `fixed` needs `xbox360` or `xbox360-numbered`. A daemon on `mirror` or
`danstick` is switched to `xbox360-numbered` -- every slot its own GUID, which
Ryujinx needs -- when `fixed` is chosen, at startup or by `slots`, and
`identity` refuses `mirror` and `danstick` while slots are fixed. Choose
`xbox360` explicitly for the one shared GUID.

**`state` says which is in force**: `slot_mode`, `slot_count`, `on_leave`
and `layout`. A daemon that predates them is on demand, by position. `ensure-daemon` compares them as it
compares `identity`, so run it with the same `DANSTICK_SLOTS` the daemon was
started with.

Change it before a launch, not during one: switching to `on-demand` or to
fewer slots destroys the slots nobody sits in, and a game bound to them keeps
a device that no longer sends anything. A count outside 1 to 16 or a name
danstick does not know is an `error`, with nothing changed.
