# sd-devices

Use a Stream Deck + with KnobDeck: its keys, display strip and dials. No actions of its own: the plugin
brings the hardware, KnobDeck's profiles decide what it does.

## What it does

- **A device profile type** (`keys4x2-dials4`): the editor draws the device, the 8 keys on the screen, the
  strip along its bottom with one section per dial, and the 4 dials under it. You drop a dial action on a dial
  (its tile shows in that dial's strip section) and any key action on a key.
- **Keys** show what KnobDeck resolves for the tile: title, icon and state, as pictures the plugin draws.
- **Dials**: turn and press go to the dial slot (Single, Stack, Wheel or Trigger layout). Tapping a strip
  section is that dial's press.
- Switch the device on, give it profiles and a default in **Devices > Hardware**.

## Setup

- The device must be free: close any other program that uses it (the vendor's app, OpenDeck).
- **Linux**: the plugin opens the device through `hidraw`; the usual udev rule that gives your user access
  to the vendor's devices (USB id `0fd9`) is needed.

## Status

Written from the vendor's public HID documentation and tested against a virtual device
(`knobdeck-dev-tools/sd-fake-usb`), not on real hardware yet. Assumed, to verify on a real device: that keys
are numbered left to right, top to bottom, and that touch coordinates are strip coordinates.
