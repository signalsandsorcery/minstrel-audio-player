# Minstrel Audio Player

**The cross-platform Signals & Sorcery audio player (macOS, Windows, Linux, Web/WASM, iOS, Android).**

Minstrel is built 100% on the MIT-licensed Signals & Sorcery Rust audio components (`aethergate`, `cantrips`, `scriptorium`, `orrery`, `wayfinder`). It evolves from a gapless Simple Audio Player into a Multi-Stem Arrangement Player and a Nonlinear Interactive Music Player (`.sasplay`) with autonomous screen-off pocket listening.

**Status: Early M0/M1 prototype (`crates/minstrel-engine`).**

## What exists now (`crates/minstrel-engine`)

- **Simple Audio Playback:** Decodes WAV, AIFF, and QOA bytes via `scriptorium-codec`, plays gaplessly through `aethergate::Process` (`Offline`, `WebRunner`, or native OS backends), and applies `cantrips::gain::Gain` + `cantrips::limiter::Limiter` (`LimiterConfig::SAFETY`) + atomic peak/RMS meters.
- **Nonlinear Interactive & Autonomous Playback:** Drives `wayfinder::Director` across Themes $A, B, C$ and transition bridges with pre-entry pickups, post-exit tail fadeouts, and autonomous progression for passive listening.
- **6-Platform Core:** Compiles and passes tests with zero `unsafe` code across Desktop, `wasm32-unknown-unknown`, `aarch64-linux-android`, and `aarch64-apple-ios`.

## Licence

GPL-3.0-or-later (underlying S&S audio components are MIT).
