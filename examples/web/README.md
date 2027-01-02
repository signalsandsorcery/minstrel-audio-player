# Minstrel in a Web Browser

Zero-bundler `AudioWorklet` + WebAssembly demo running `wayfinder` (3-theme bar-quantized transitions), `scriptorium-codec` (QOA), `cantrips` (gain + safety limiter + meters), and `aethergate-web`.

From `minstrel-audio-player/`:

```sh
cargo build --release -p minstrel-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/minstrel_web.wasm examples/web/
python3 -m http.server 8080 --bind 127.0.0.1 --directory examples/web
```

Then open <http://127.0.0.1:8080/>.

## A song from a file

`start_sasplay(ptr, len, loop_song)` opens the bytes of a `.sasplay` file and answers how many scenes it has, or 0 if it refuses the file.
`start_sasplay_at_rate` also takes the rate of the page's `AudioContext`.

Where a song has several sounds between two scenes, another one plays each time. `start_sasplay_seeded` takes a seed as its last
argument: give it a new one from `crypto.getRandomValues`, or the first playing after every load of the page is the same.

## Scene requests are answered

`{ type: 'theme', id }` is answered once, by the next rendered block:
`{ type: 'scene', serial, code, held, theme, pending }`. `serial` counts scene answers from 1. `code` is
`minstrel_engine::SceneCode::number`. The numbers go on from Stay's, so one table serves both.

| `code` | Text | Meaning |
|---|---|---|
| 12 | `SCENE_QUEUED` | The change is pending: the scene comes at the playing scene's next boundary. |
| 13 | `SCENE_CHANGE_CANCELLED` | The scene asked for is the one playing: the pending change was taken back. |
| 14 | `SCENE_ALREADY_PLAYING` | The scene asked for is the one playing and nothing was pending. |
| 15 | `SCENE_UNKNOWN` | Refused: the song has no such scene. |
| 16 | `SCENE_NO_JOIN` | Refused: the song has no join from the scene playing to the one asked for. |
| 17 | `SCENE_TOO_LATE` | Refused: another scene change is committed. |
| 18 | `SCENE_IN_TRANSITION` | Refused: a transition is playing. It completes. Known limit: the request is not kept for the scene that follows, so ask again once that scene plays. |
| 11 | `UNSUPPORTED` | Refused: the player is not playing an interactive song. |

Two requests before one block are one: the later. It gets the one answer. While the music is paused a request waits and
is answered when it goes on. In a song from a file, a request during a transition is kept for the scene that follows.

The page does not show these answers yet.

## What is heard

`{ type: 'latency', seconds }` tells the player how long after it is rendered the music is heard. The page sends
`AudioContext.baseLatency + AudioContext.outputLatency` at the start and once a second, because a headset can join.
`presentation_ptr()` then points to 10 doubles for the scene, the frame and the time that are heard now, for lyrics and
lights. Their order is in `minstrel-web`'s source. The page does not draw with them yet.

## Steer it with one number

Turn on **A game chooses the theme** and move **Danger in the game**. A game knows when a fight begins and can ask for its scene directly: do
that where you can. Where all it has is a number that moves, [`steer.mjs`](steer.mjs) makes scenes out of it. Copy it and change
it; it is not a part of the player.

| Setting | At first | Change it when |
|---|---|---|
| `edges` | 1/3 and 2/3 | The scenes should begin elsewhere. One edge fewer than there are scenes. |
| `smooth` | 2 s | Short fights change the music and should not: try 8 s. Slow changes are heard later then. |
| `margin` | 0.06 | The value trembles around an edge, and the music goes back and forth. |
| `silence` | 10 s | The game may say nothing for longer than that. |

- **Look again and again,** as the page does ten times a second, and ask when the scene wanted neither plays nor comes next. A game that asks
  only when its wish changes loses a wish made during a transition (`SCENE_IN_TRANSITION`).
- **A person goes before the game.** A press on a theme turns the steering off.
- `{ type: 'meters', peak, rms, theme, pending }` comes about 20 times a second. `theme` is the scene playing and `pending` the one that
  comes next (-1 for none).
- This is for a piece that stays in its scene until it is asked, as the built-in one does. A song from a file goes on to its next scene
  by itself.

## When the next scene comes

Two exports say more about the scene that `pending_theme()` names, as of the last rendered block:

| Export | Value |
|---|---|
| `pending_by()` | 0 nothing is pending, or not known. 1 the song goes on by itself. 2 the listener asked for it. 2 without a pending scene is the end of the song, asked for with `finish()`. |
| `pending_song_frame()` | Where in the song the scene that plays is left, or -1. Take away the seventh number of `presentation_ptr()`, divide by 48,000, and you have the seconds that are still heard before the change. |

Ask for the scene that comes anyway, and the change stays the song's own. A request made during a transition has no frame
until the transition ends. The built-in piece answers 0 and -1; songs from a file answer in full.

## Stay

The worklet takes two more messages and sends one. The page has no Stay button yet.

| To the worklet | What it does |
|---|---|
| `{ type: 'stay' }` | Keeps the scene that is playing at its next boundary. A pending scene change is taken back if its own audio has not begun. |
| `{ type: 'withdraw-stay' }` | Withdraws a Stay before the boundary it holds. |

Each is answered once, by the next rendered block: `{ type: 'stay', serial, code, held, theme, pending }`. `serial`
counts answers from 1. `held` says whether a boundary is held, `theme` is the scene playing and `pending` the
scene a pending change leads to (-1 for none). `code` is `minstrel_engine::StayCode::number`:

| `code` | Text | Meaning |
|---|---|---|
| 1 | `STAY_HELD` | The scene's next boundary is held: it plays once more from its top. |
| 2 | `STAY_HELD_CHANGE_CANCELLED` | The pending change was taken back, and the boundary is held. |
| 3 | `STAY_CHANGE_CANCELLED` | The pending change was taken back. Nothing is held: this visit's Stay was used. |
| 4 | `STAY_WITHDRAWN` | The held boundary was withdrawn and the Stay given back. |
| 5 | `STAY_IN_TRANSITION` | Refused: a transition is playing. It completes. |
| 6 | `STAY_TOO_LATE` | Refused: the change is committed, or the pass has ended. |
| 7 | `STAY_SPENT` | Refused: this visit's Stay was used on an earlier pass. |
| 8 | `STAY_ALREADY_HELD` | Refused: the boundary is already held. |
| 9 | `STAY_NOT_HELD` | Refused: nothing is held to withdraw. |
| 10 | `STAY_COMMITTED` | Refused: the held boundary has been reached. |
| 11 | `UNSUPPORTED` | Refused: the player is not playing an interactive song. |

## Charms

The page shows what is heard beside Play, at all times, and gives the song back with one tap.

| To the worklet | What it does |
|---|---|
| `{ type: 'charm', mode }` | Chooses a Charm: 0 none, 1 Beatrify, 2 Voice Overlay, 3 Hostile Stall, which fails on purpose, 4 Pocket Dub, 5 Deep Work Focus. |
| `{ type: 'original-mix', on }` | Plays the song without the Charm, over 50 ms. The Charm stays chosen. |

The worklet sends `{ type: 'charm', badge, tier }` after its first block and whenever one of them changes, also when the
engine sets a Charm aside by itself. `badge` is 0 `ORIGINAL MIX`, 1 `CHARM ACTIVE` or 2 `CHARM SHED`. `tier` is
`CharmQualityTier`: 0 full, 1 reduced, 2 without overlays, 3 bypassed.

**Break the Charm** chooses Hostile Stall, and a second press brings the earlier Charm back. Hostile Stall reports
ten times the time a block allows, so the player sets it aside. The time is a made-up number: nothing holds the audio
thread up. A player cannot interrupt a Charm that does, and one that took 50 ms would be heard as a gap.

`node --test examples/web/steer.test.mjs` checks the rules of the slider.
`node --test examples/web/worklet.test.mjs` checks the Charm messages with a stand-in for the engine.
`node --test examples/web/player.test.mjs` checks requests, Stay, the slider and whole songs with the real one, so build it first.
