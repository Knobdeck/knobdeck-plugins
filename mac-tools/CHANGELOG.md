# Changelog

## 1.9.0

- Dial counterparts for Microphone Level, Device Volume and Display Brightness (for hardware dials: turn left / right changes the value by the step, a press mutes where there is a mute).

## 1.8.1

- A proper app icon in the Plugins store and sidebar (`icons/app-icon.svg`).

## 1.8.0

- New audio actions, matching Win Tools and Linux Tools (same ids and settings): Device Volume
  slider, Mute Device, Set Audio Device, Toggle Audio Device and Push to Talk. Output volume uses
  the system's virtual main volume (AudioToolbox), else the device's own volume controls; devices
  are remembered by their CoreAudio UID.
