# Walk and bind the stick clicks, the home button, the touchpad and mute

## What GOTG wants

A PS4 or PS5 pad drawn with every control on it, every one of them walked,
bound and tried in the overlay's menu: L3, R3, the PS button, the touchpad
click and (on a DualSense) mute, as well as the 22 controls it has today.
`config/controllers/ps4.yaml` and `src/ui/assets/controllers/dualsense.svg`
already carry anchors for them, named the way SDL names them: `leftstick`,
`rightstick`, `guide`, `touchpad`, `misc1`.

## What happens today

`Control` (`danstick-core/src/control.rs`) is 22 controls and
`"guide".parse::<Control>()` is an error by test. The xbox clone passes
BTN_MODE/THUMBL/THUMBR through (`xbox.rs`, `standard.rs`), so a seated pad's
L3 reaches a game. Nothing can walk, `bind` or `forget` it, though, and a pad
whose L3 is on an odd button index has no way to be put right. A config that
lists those controls fails GOTG's check against the layout, so the overlay
cannot name them.

## What would be enough

- `leftstick`, `rightstick`, `guide`, `touchpad` and `misc1` as `Control`s,
  appended to `CANONICAL_ORDER` (it says it is never reordered), with their
  SDL fields.
- A `ps4` layout (or `generic` grown by those five) that walks them after the
  22. A pad without a touchpad or mute skips them the way any walk skips a
  control (a hold or a timeout), not by failing.
- `bind`, `forget` and the clone's report treat them like any other button.
- `guide` stays out of the game while the overlay's menu has focus, as every
  control already does under `focus`.

## How GOTG will check it

With the pin bumped, add those five to `ps4.yaml`'s `controls` and switch its
`layout`. Walk a DualSense from the menu: the panel lights each of the 27, and
a rebind of L3 onto R3 in shadPS4 moves the camera reset to the right stick.
