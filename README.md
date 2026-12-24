# Minstrel Audio Player

<p align="center">
  <img src="docs/images/minstrel.png" alt="A mechanical harp sends waves to twin gramophone horns" width="540">
</p>

**The Signals & Sorcery interactive audio player prototype, with a Rust playback core and a browser prototype.**

Part of [Signals & Sorcery](https://signalsandsorcery.com/), a platform for creating and playing interactive music. Minstrel is the player: it plays a song exported as one `.sasplay` file and lets the listener choose a path through it.

Minstrel combines Signals & Sorcery audio libraries in a Rust player. The project explores gapless playback, multi-stem arrangements and nonlinear interactive music using the draft [`.sasplay` format](https://github.com/signalsandsorcery/runepact-contract).

**Status: Early prototype.** The [engine](crates/minstrel-engine/) and [web crate](crates/minstrel-web/) are public. Native Android and iOS playback are under development.

[Components](https://signalsandsorcery.com/components/) · [Grimoire](https://github.com/signalsandsorcery/grimoire-daw-engine) · [Wayfinder](https://github.com/signalsandsorcery/wayfinder-interactive-music)

## Before building

The [engine manifest](crates/minstrel-engine/Cargo.toml) uses relative paths to sibling repositories. Keep Aethergate, Cantrips, Procession, Scriptorium, Wayfinder and the interactive contract beside this checkout under their GitHub repository names. The manifest pins no revisions: it builds with whatever is checked out beside it. See the [toolchain file](rust-toolchain.toml) for the Rust version.

## What exists now (`crates/minstrel-engine`)

- **Simple Audio Playback:** Decodes WAV, AIFF, and QOA bytes via `scriptorium-codec`, plays gaplessly through `aethergate::Process` (`Offline`, `WebRunner`, or native OS backends), and applies `cantrips::gain::Gain` + `cantrips::limiter::Limiter` (`LimiterConfig::SAFETY`) + atomic peak/RMS meters.
- **Songs of format version 2 and 3:** `song::open_song` takes the bytes of a `.sasplay` file, checks and decodes the whole song through `runepact-reader`, or refuses it with the format's code. Wayfinder's `JoinDirector` says what sounds at every frame: the scenes, their joins at the exact frames, the artist's Stay, the exit and the final silence. At 0 dB the samples that come out are the song's own. A song is decoded when it opens, not while it plays: three minutes take about 33 MiB. The browser runner does not open these songs yet.
- **Nonlinear Interactive & Autonomous Playback:** Drives `wayfinder::Director` across Themes $A, B, C$ and transition bridges with pre-entry pickups, post-exit tail fadeouts, and autonomous progression for passive listening.
- **Platform scope:** the playback core and browser runner are developer targets. Check [Aethergate](https://github.com/signalsandsorcery/aethergate-audio-platform) for native device support.

Hear nothing, but see that a song plays whole:

```sh
cargo run -p minstrel-native -- --offline crates/minstrel-engine/tests/two-scenes.sasplay
```

It renders the song from its entrance to the end of its final silence and prints its length, its peak and the SHA-256 of its 16-bit samples.

## Playback roadmap

The first Lab export phase gives Minstrel one song with rendered scenes and directed transitions, including entrances from silence and exits to silence. The player will follow authored joins whether the listener picks a scene or automatic playback advances the song.

The second phase extends `.sasplay` to multiple songs and stable scene identities. Minstrel will resolve song destinations and direct scene destinations across songs, along the paths the author defines. Earlier draft bundles stay part of playback regression testing. [Lab workflow](https://signalsandsorcery.com/app/#from-studio-to-lab)

## Licence

MIT. See [LICENSE](LICENSE).
