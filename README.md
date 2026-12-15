# Minstrel Audio Player

**The Signals & Sorcery interactive audio player prototype, with a Rust playback core and a browser prototype.**

Minstrel is built 100% on the MIT-licensed Signals & Sorcery Rust audio components (`aethergate`, `cantrips`, `scriptorium`, `orrery`, `wayfinder`). The project explores gapless playback, multi-stem arrangements and nonlinear interactive music using the draft [`.sasplay` format](https://github.com/signalsandsorcery/sas-interactive-contract).

**Status: Early prototype.** The [engine](crates/minstrel-engine/) and [web crate](crates/minstrel-web/) are public. Native Android and iOS playback are under development.

[Components](https://signalsandsorcery.com/components/) · [Grimoire](https://github.com/signalsandsorcery/grimoire-daw-engine) · [Wayfinder](https://github.com/signalsandsorcery/wayfinder-interactive-music)

## What exists now (`crates/minstrel-engine`)

- **Simple Audio Playback:** Decodes WAV, AIFF, and QOA bytes via `scriptorium-codec`, plays gaplessly through `aethergate::Process` (`Offline`, `WebRunner`, or native OS backends), and applies `cantrips::gain::Gain` + `cantrips::limiter::Limiter` (`LimiterConfig::SAFETY`) + atomic peak/RMS meters.
- **Nonlinear Interactive & Autonomous Playback:** Drives `wayfinder::Director` across Themes $A, B, C$ and transition bridges with pre-entry pickups, post-exit tail fadeouts, and autonomous progression for passive listening.
- **Platform scope:** the playback core and browser runner are developer targets. Check [Aethergate](https://github.com/signalsandsorcery/aethergate-audio-platform) for native device support.

## Playback roadmap

The first Lab export phase gives Minstrel one song with rendered scenes and directed transitions, including entrances from silence and exits to silence. The player will follow authored joins whether the listener picks a scene or automatic playback advances the song.

The second phase extends `.sasplay` to multiple songs and stable scene identities. Minstrel will resolve song destinations and direct scene destinations across songs, along the paths the author defines. Earlier draft bundles stay part of playback regression testing. [Lab workflow](https://signalsandsorcery.com/app/#from-studio-to-lab)

## Licence

The [workspace manifest](Cargo.toml) declares GPL-3.0-or-later. The underlying Signals & Sorcery audio components use MIT.
