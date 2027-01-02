# Minstrel Audio Player

<p align="center">
  <img src="docs/images/minstrel.png" alt="A mechanical harp sends waves to twin gramophone horns" width="100%">
</p>

**The interactive music player of Signals & Sorcery: a Rust playback core that runs on the desktop and in the browser.**

Part of [Signals & Sorcery](https://signalsandsorcery.com/), a platform for creating and playing interactive music. Minstrel is the player: it plays a song exported as one `.sasplay` file and lets the listener choose a path through it.

Minstrel combines Signals & Sorcery audio libraries in a Rust player. It plays the scenes of a song and the transitions between them without a gap, from one file in the open [`.sasplay` format](https://github.com/signalsandsorcery/runepact-contract).

**Status: [Developer preview](https://signalsandsorcery.com/components/#what-the-status-means).** It plays whole songs, and its shape still changes: the place to be if you want a say in it. Start with the [engine](crates/minstrel-engine/) or the [web crate](crates/minstrel-web/). Android and iOS are being built.

[Components](https://signalsandsorcery.com/components/) · [Grimoire](https://github.com/signalsandsorcery/grimoire-daw-engine) · [Wayfinder](https://github.com/signalsandsorcery/wayfinder-interactive-music)

## Before building

This repository builds alone. The [workspace manifest](Cargo.toml) names Aethergate, Cantrips, Procession, Scriptorium, Wayfinder and the interactive contract, each by its commit, and Cargo fetches them. See the [toolchain file](rust-toolchain.toml) for the Rust version.

## What exists now (`crates/minstrel-engine`)

- **Simple Audio Playback:** Decodes WAV, AIFF, and QOA bytes via `scriptorium-codec`, plays gaplessly through `aethergate::Process` (`Offline`, `WebRunner`, or native OS backends), and applies `cantrips::gain::Gain` + `cantrips::limiter::Limiter` (`LimiterConfig::SAFETY`) + atomic peak/RMS meters.
- **Songs of format version 2 and 3:** `song::open_song` takes the bytes of a `.sasplay` file, checks and decodes the whole song through `runepact-reader`, or refuses it with the format's code. Wayfinder's `JoinDirector` says what sounds at every frame: the scenes, their joins at the exact frames, the artist's Stay, the exit and the final silence. A song can also begin at a scene that the listener chooses (`starting_at`). At 0 dB the samples that come out are the song's own. A song is decoded when it opens, not while it plays: three minutes take about 33 MiB. In the browser, `minstrel-web` exposes `alloc_bytes`, `start_sasplay`, `free_bytes`, `scene_count`, `theme_of_scene`, `trigger_theme`, `stay`, `withdraw_stay`, `finish`, and `is_finished`. (`.sasplay` playback uses `runepact-reader`, `wayfinder::JoinDirector`, `aethergate`, and `cantrips::gain`/meters; `orrery-time`, `procession`, and `scriptorium-codec` are used in the timeline/clip engine modes.)
- **Songs that play while they arrive:** `song::open_arriving_song` reads a song's directory and manifest, and gives an `ArrivingSong` for the audio thread and a `Loader` for a thread of your own. If the next scene will not be here in time, the one that plays is heard again, a passage of it or all of it, until it is. Only where nothing can be repeated does the song wait in silence, and it goes on at the next frame. A song of one scene begins with its first piece of sound as well; how it loops is found while it arrives. `minstrel-fetch` is the source for a song on a server: your app makes the HTTP requests. The native and the browser player in this repository still open the whole file first.
- **Transitions that are music of their own:** one can be up to 20 seconds long. Where a song has several sounds between the same two scenes, another one plays each time. `start_seeded` (in the browser `start_sasplay_seeded`) plays the same ones again for the same seed.
- **Stems without clicks:** `MinstrelControls` sets the gain, mute and ducking of each stem while it plays. A change takes 20 ms and ends exactly at the level that was asked for.
- **Nonlinear Interactive & Autonomous Playback:** Drives `wayfinder::Director` across Themes $A, B, C$ and transition bridges with pre-entry pickups, post-exit tail fadeouts, and autonomous progression for passive listening.
- **Platform scope:** the playback core and browser runner are developer targets. Check [Aethergate](https://github.com/signalsandsorcery/aethergate-audio-platform) for native device support.

See that a song plays whole, without a sound:

```sh
cargo run -p minstrel-native -- --offline crates/minstrel-engine/tests/two-scenes.sasplay
# The same, and what is heard as a WAV file:
cargo run -p minstrel-native -- --offline-wav crates/minstrel-engine/tests/two-scenes.sasplay heard.wav
```

It renders the song from its entrance to the end of its final silence and prints its length, its peak and the SHA-256 of its 16-bit samples.

## Play a song in your own program

The song is a `Process` of [Aethergate](https://github.com/signalsandsorcery/aethergate-audio-platform). Give it to a device, or render it into a buffer as here:

```rust
use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, RATE, open_song};

# let bytes = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/two-scenes.sasplay"));
// let bytes = std::fs::read("song.sasplay")?;
let song = open_song(bytes)?; // checks and decodes the whole song: not on the audio thread
for scene in &song.song().scenes {
    println!("{}", scene.name);
}

let controls = Arc::new(MinstrelControls::default());
let player = song.start(Ending::Stop, Arc::clone(&controls));
let mut out = Offline::new(RATE, 2, 256, Box::new(player));
let mut block = [0.0_f32; 512]; // 256 frames, left and right
out.render(&mut block);

// The listener picks the second scene. It comes where the scene that plays has its transition to it.
controls.request_theme(song.theme_of_scene(1).expect("the song has two scenes"));
while !controls.is_finished() {
    out.render(&mut block);
}
# Ok::<(), minstrel_engine::song::Refusal>(())
```

`controls.presentation()` says what is heard now: the scene, the song's frame and the time, one output latency behind what is rendered. Lyrics and lights belong with it. A device that gives its latency is asked; otherwise say it with `set_output_latency_frames`.

`controls.request_stay()` keeps the scene that plays for one more round, `request_finish()` ends the song through its own exit, and `snapshot()` says which scene plays and what was answered. All of them can be called from any thread.

## Not in it yet

- **Several songs in one file,** with transitions between songs. The [format](https://github.com/signalsandsorcery/runepact-contract) does not have that yet either.

## Questions, bugs and changes

Ask in [Discussions](https://github.com/orgs/signalsandsorcery/discussions). Report a bug in [this repository's issues](https://github.com/signalsandsorcery/minstrel-audio-player/issues).
Before you send a change, read [how to contribute](https://github.com/signalsandsorcery/.github/blob/main/CONTRIBUTING.md). A security problem goes by
[this way](https://github.com/signalsandsorcery/.github/blob/main/SECURITY.md), not into an issue.

## Licence

MIT. See [LICENSE](LICENSE).
