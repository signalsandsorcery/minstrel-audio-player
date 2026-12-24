# Notes for agents and contributors

The interactive music player prototype: a playback engine and a browser runner for `.sasplay` songs.

Read [README.md](README.md) first: it says what exists today and what is planned. Do not use or document a planned API.

## Rules

- **No unsafe code in the engine.** The web crate has only the exports a browser needs.
- **The audio callback never allocates, frees, locks, waits or makes a system call.** Build what it needs beforehand and hand it over.
- **The format belongs to its own repository.** Read bundles through `runepact`; do not parse one here.
- **Decisions belong to Wayfinder.** The player asks the director what comes next.
- **A change comes with the test that fails without it.**

## Before you push

```sh
cargo test --workspace
```

This repository has no CI yet, so run them yourself before you push.

The manifests use sibling repositories by path. Clone these beside this one, under their GitHub names: `aethergate-audio-platform`, `cantrips-audio-dsp`, `procession-timeline-engine`, `runepact-contract`, `scriptorium-audio-media` and `wayfinder-interactive-music`. There is no lockfile here, so do not add `--locked`.
