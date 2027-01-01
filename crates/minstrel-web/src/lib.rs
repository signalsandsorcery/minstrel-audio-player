//! Zero-bundler `wasm32-unknown-unknown` AudioWorklet exports for Minstrel.
#![deny(clippy::print_stderr, clippy::print_stdout)]

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::sync::Arc;

use aethergate_web::WebRunner;
use minstrel_engine::charm_host::{CharmMode, CharmRuntime};
use minstrel_engine::song::{Ending, RATE as SONG_RATE, fresh_seed, open_song};
use minstrel_engine::{AudioClip, MinstrelControls, MinstrelProcess, SegmentBank};
use orrery_time::{Grid, MeterChange, PPQ, TempoChange, TempoMap};
use scriptorium_codec::qoa;
use wayfinder::{
    BridgeId, BridgeSpec, SyncRule, ThemeId, ThemeSpec, TransitionEdge, TransitionGraph,
    TransitionKind,
};

const MAX_FRAMES: usize = 128;
/// No scene, as the C header has it. JavaScript reads it as `-1`. A song's first scene is `0`.
const NO_SCENE: u32 = u32::MAX;

struct WebState {
    runner: WebRunner,
    controls: Arc<MinstrelControls>,
    song_themes: Vec<u32>,
    charm: CharmRuntime,
    charm_out: [[f32; MAX_FRAMES]; 2],
    charm_active_out: bool,
    /// What [`presentation_ptr`] points to.
    clock: [f64; 10],
}

thread_local!(static STATE: RefCell<Option<WebState>> = const { RefCell::new(None) });

fn synth_chord_qoa(rate: u32, freqs: &[f32], len_frames: usize) -> Arc<AudioClip> {
    let mut left = Vec::with_capacity(len_frames);
    let mut right = Vec::with_capacity(len_frames);
    let fade = (rate / 100).max(1) as usize;
    for i in 0..len_frames {
        let t = i as f32 / rate as f32;
        let mut s = 0.0f32;
        for (idx, &f) in freqs.iter().enumerate() {
            let amp = 0.16 / (idx as f32 + 1.0);
            s += amp * (t * f * core::f32::consts::TAU).sin();
        }
        // Gentle envelope at loop boundaries
        let env = if i < fade {
            i as f32 / fade as f32
        } else if i + fade > len_frames {
            (len_frames - i) as f32 / fade as f32
        } else {
            1.0
        };
        left.push(s * env);
        right.push(s * env * 0.95);
    }
    let encoded = qoa::encode_qoa(&[&left, &right], rate).expect("valid QOA encode");
    Arc::new(AudioClip::decode_bytes(&encoded).expect("valid QOA decode"))
}

/// Initializes a 3-theme (A, B, C) interactive QOA piece at `sample_rate`.
#[unsafe(no_mangle)]
pub extern "C" fn start(sample_rate: u32) -> bool {
    let rate = sample_rate.clamp(8_000, 192_000);
    let Ok(map) = TempoMap::new(
        rate,
        &[TempoChange::new(0, 120_000)],
        &[MeterChange::new(0, 4, 4)],
    ) else {
        return false;
    };
    let map = Arc::new(map);
    // 2 bars at 120 bpm = 4 seconds
    let two_bars = 8 * PPQ;
    let one_bar = 4 * PPQ;
    let two_bar_frames = map.frame_at(two_bars) as usize;
    let one_bar_frames = map.frame_at(one_bar) as usize;

    let mut bank = SegmentBank::default();
    // Theme A (C minor), Theme B (Ab major), Theme C (G7 tension), Bridge (riser)
    bank.insert_theme(
        ThemeId(1),
        synth_chord_qoa(rate, &[261.63, 311.13, 392.00], two_bar_frames),
    );
    bank.insert_theme(
        ThemeId(2),
        synth_chord_qoa(rate, &[207.65, 261.63, 311.13], two_bar_frames),
    );
    bank.insert_theme(
        ThemeId(3),
        synth_chord_qoa(rate, &[196.00, 246.94, 349.23], two_bar_frames),
    );
    bank.insert_bridge(
        BridgeId(10),
        synth_chord_qoa(rate, &[293.66, 392.00, 493.88], one_bar_frames),
    );

    let make_theme = |id: ThemeId| ThemeSpec {
        id,
        tempo_map: map.clone(),
        length_ticks: two_bars,
        exit_cues: Vec::new(),
        post_exit_tail_frames: (rate / 4) as u64,
        default_sync: SyncRule::Grid(Grid::Bar),
        autonomous: None,
    };

    let mut edges = Vec::new();
    for from in [1u32, 2, 3] {
        for to in [1u32, 2, 3] {
            if from != to {
                edges.push(TransitionEdge {
                    from: ThemeId(from),
                    to: ThemeId(to),
                    sync: None,
                    kind: TransitionKind::Bridge(BridgeId(10)),
                });
            }
        }
    }

    let Ok(graph) = TransitionGraph::new(
        ThemeId(1),
        vec![
            make_theme(ThemeId(1)),
            make_theme(ThemeId(2)),
            make_theme(ThemeId(3)),
        ],
        vec![BridgeSpec {
            id: BridgeId(10),
            tempo_map: map,
            length_ticks: one_bar,
            pre_entry_ticks: 0,
            post_exit_tail_frames: (rate / 8) as u64,
        }],
        edges,
        Vec::new(),
    ) else {
        return false;
    };

    let controls = Arc::new(MinstrelControls::default());
    let proc = MinstrelProcess::new_interactive(graph, bank, 42, Arc::clone(&controls));
    let runner = WebRunner::new(Box::new(proc), rate, 2, MAX_FRAMES as u32);
    STATE.set(Some(WebState {
        runner,
        controls,
        song_themes: vec![1, 2, 3],
        charm: CharmRuntime::new(rate, MAX_FRAMES),
        charm_out: [[0.0; MAX_FRAMES]; 2],
        charm_active_out: false,
        clock: [0.0; 10],
    }));
    true
}

/// Allocates a zero-filled byte buffer in WebAssembly linear memory so the host can copy a `.sasplay` file into it.
/// Free it with [`free_bytes`] after calling [`start_sasplay`].
#[unsafe(no_mangle)]
pub extern "C" fn alloc_bytes(len: usize) -> *mut u8 {
    if len == 0 {
        return core::ptr::null_mut();
    }
    let buf = vec![0u8; len].into_boxed_slice();
    Box::into_raw(buf).cast::<u8>()
}

/// Frees a buffer previously returned by [`alloc_bytes`].
///
/// # Safety
/// `ptr` must have been returned by [`alloc_bytes`] with the exact same `len` and must not be freed more than once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn free_bytes(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    // SAFETY: Caller guarantees `ptr` came from `alloc_bytes(len)` and has not been freed yet.
    unsafe {
        let slice = core::ptr::slice_from_raw_parts_mut(ptr, len);
        drop(Box::from_raw(slice));
    }
}

/// Opens a `.sasplay` (format version 2 or 3) archive from linear memory and starts interactive playback at 48 kHz.
/// Returns the number of scenes on success, or `0` if the pointer is null/empty or the archive is refused.
///
/// # Safety
/// When `ptr` is non-null and `len > 0`, `ptr..ptr.add(len)` must be valid for immutable reads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn start_sasplay(ptr: *const u8, len: usize, loop_song: bool) -> i32 {
    // SAFETY: Caller upholds the same pointer validity contract.
    unsafe { start_sasplay_at_rate(ptr, len, loop_song, SONG_RATE) }
}

/// Opens a `.sasplay` (format version 2 or 3) archive from linear memory and starts interactive playback
/// resampled seamlessly to `sample_rate` Hz (for example `AudioContext.sampleRate` at `44_100`, `48_000`, `96_000`, or `192_000` Hz).
/// Returns the number of scenes on success, or `0` if the pointer is null/empty or the archive is refused.
///
/// # Safety
/// When `ptr` is non-null and `len > 0`, `ptr..ptr.add(len)` must be valid for immutable reads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn start_sasplay_at_rate(
    ptr: *const u8,
    len: usize,
    loop_song: bool,
    sample_rate: u32,
) -> i32 {
    // SAFETY: Caller upholds the same pointer validity contract.
    unsafe { start_sasplay_seeded(ptr, len, loop_song, sample_rate, fresh_seed() as u32) }
}

/// As [`start_sasplay_at_rate`]. Where a song has several sounds between two scenes, `seed` decides which of them plays each
/// time: give another one each time, for instance from `crypto.getRandomValues`. Without it the first playing after every
/// load of the page is the same.
///
/// # Safety
/// When `ptr` is non-null and `len > 0`, `ptr..ptr.add(len)` must be valid for immutable reads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn start_sasplay_seeded(
    ptr: *const u8,
    len: usize,
    loop_song: bool,
    sample_rate: u32,
    seed: u32,
) -> i32 {
    if ptr.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: Caller guarantees `ptr` is valid for reading `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let Ok(song) = open_song(bytes) else {
        return 0;
    };
    let host_rate = if sample_rate == 0 {
        SONG_RATE
    } else {
        sample_rate
    };
    let count = song.song().scenes.len();
    let song_themes: Vec<u32> = (0..count)
        .map(|i| song.theme_of_scene(i).map_or(0, |t| t.0))
        .collect();
    let ending = if loop_song {
        Ending::StartOver
    } else {
        Ending::Stop
    };
    let controls = Arc::new(MinstrelControls::default());
    let proc = song.start_seeded(ending, Arc::clone(&controls), u64::from(seed));
    let runner = WebRunner::new(Box::new(proc), host_rate, 2, MAX_FRAMES as u32);
    let mut charm = CharmRuntime::new(host_rate, MAX_FRAMES);
    charm.set_pact(song.pact());
    STATE.set(Some(WebState {
        runner,
        controls,
        song_themes,
        charm,
        charm_out: [[0.0; MAX_FRAMES]; 2],
        charm_active_out: false,
        clock: [0.0; 10],
    }));
    count as i32
}

/// Number of scenes in the loaded song (`0` before start).
#[unsafe(no_mangle)]
pub extern "C" fn scene_count() -> u32 {
    STATE.with_borrow(|s| s.as_ref().map_or(0, |st| st.song_themes.len() as u32))
}

/// Theme id to pass to [`trigger_theme`] for `scene_index` (`-1` when out of range or before start).
#[unsafe(no_mangle)]
pub extern "C" fn theme_of_scene(scene_index: u32) -> i32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .and_then(|st| st.song_themes.get(scene_index as usize).copied())
            .and_then(|id| i32::try_from(id).ok())
            .unwrap_or(-1)
    })
}

/// Requests finishing the active song through its exit and final silence.
#[unsafe(no_mangle)]
pub extern "C" fn finish() {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.request_finish();
        }
    });
}

/// Whether the active song has finished playing.
#[unsafe(no_mangle)]
pub extern "C" fn is_finished() -> bool {
    STATE.with_borrow(|s| s.as_ref().is_some_and(|st| st.controls.is_finished()))
}

/// Renders `frames` (`<= 128`) into the planar output buffers.
#[unsafe(no_mangle)]
pub extern "C" fn process(frames: usize) {
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s {
            let n = frames.min(MAX_FRAMES);
            st.runner.render_quantum(n);
            st.charm.set_presentation(st.controls.presentation());
            if st.charm.is_passthrough() {
                st.charm_active_out = false;
            } else if let (Some(dry_l), Some(dry_r)) = (
                st.runner.planar_out_channel(0, MAX_FRAMES),
                st.runner.planar_out_channel(1, MAX_FRAMES),
            ) {
                let mut tmp_l = [0.0f32; MAX_FRAMES];
                let mut tmp_r = [0.0f32; MAX_FRAMES];
                st.charm
                    .process_planar(&dry_l[..n], &dry_r[..n], &mut tmp_l[..n], &mut tmp_r[..n]);
                st.charm_out[0][..n].copy_from_slice(&tmp_l[..n]);
                st.charm_out[1][..n].copy_from_slice(&tmp_r[..n]);
                st.charm_active_out = true;
            }
        }
    });
}

/// Pointer to planar output channel `ch` (`0` = L, `1` = R).
#[unsafe(no_mangle)]
pub extern "C" fn output_ptr(ch: usize) -> *const f32 {
    STATE.with_borrow(|s| {
        let Some(st) = s.as_ref() else {
            return core::ptr::null();
        };
        if st.charm_active_out {
            st.charm_out
                .get(ch)
                .map_or(core::ptr::null(), |buf| buf.as_ptr())
        } else {
            st.runner
                .planar_out_channel(ch, MAX_FRAMES)
                .map_or(core::ptr::null(), |slice| slice.as_ptr())
        }
    })
}

/// Requests a bar-quantized transition to Theme `id` (1 = A, 2 = B, 3 = C).
#[unsafe(no_mangle)]
pub extern "C" fn trigger_theme(id: u32) {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.request_theme(ThemeId(id));
        }
    });
}

/// Stay: keeps the scene that is playing at its next boundary. A pending scene change is taken back if its own
/// audio has not begun. The answer arrives with the next rendered block: read [`stay_report`].
#[unsafe(no_mangle)]
pub extern "C" fn stay() {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.request_stay();
        }
    });
}

/// Withdraws a Stay before the boundary it holds. The answer arrives with the next rendered block.
#[unsafe(no_mangle)]
pub extern "C" fn withdraw_stay() {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.withdraw_stay();
        }
    });
}

/// The latest answer to a request for a scene ([`trigger_theme`]): `serial << 8 | code`. Every request is
/// answered by the next rendered block. The serial counts scene answers from 1 and is 0 until the first, so a
/// caller that read it before asking sees its own answer when the serial changes. The code is
/// `minstrel_engine::SceneCode::number`: 12 to 14 are done (the change is pending; the scene asked for is
/// playing and the pending change was taken back; it is playing and nothing was pending), 11 and 15 to 18 are
/// refusals (not an interactive song; no such scene; no join from here; another change is committed; a
/// transition is playing).
#[unsafe(no_mangle)]
pub extern "C" fn scene_report() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref().map_or(0, |st| {
            let report = st.controls.scene_report();
            (report.serial << 8) | report.code.number()
        })
    })
}

/// The latest answer to a Stay or a withdrawal: `serial << 8 | code`. The serial counts answers from 1 and is 0
/// until the first, so a caller that read it before asking sees its own answer when the serial changes. The
/// code is `minstrel_engine::StayCode::number`: 1 to 4 are done (held; held and the change taken back; the
/// change taken back; withdrawn), 5 to 11 are refusals.
#[unsafe(no_mangle)]
pub extern "C" fn stay_report() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref().map_or(0, |st| {
            let report = st.controls.stay_report();
            (report.serial << 8) | report.code.number()
        })
    })
}

/// Whether a Stay holds the next boundary, as of the last rendered block.
#[unsafe(no_mangle)]
pub extern "C" fn stay_held() -> bool {
    STATE.with_borrow(|s| s.as_ref().is_some_and(|st| st.controls.stay_held()))
}

/// The scene that is playing or being entered, as of the last rendered block (`u32::MAX`, `-1` in JavaScript, before the
/// first block).
#[unsafe(no_mangle)]
pub extern "C" fn current_theme() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .and_then(|st| st.controls.current_theme())
            .map_or(NO_SCENE, |theme| theme.0)
    })
}

/// The destination of the pending scene change, as of the last rendered block (`u32::MAX`, `-1` in JavaScript, when none
/// is pending). In a song from a file the arrangement's own next scene is pending too.
#[unsafe(no_mangle)]
pub extern "C" fn pending_theme() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .and_then(|st| st.controls.pending_change())
            .map_or(NO_SCENE, |theme| theme.0)
    })
}

/// Whose change is pending, as of the last rendered block: 0 none, or not known; 1 the song goes on by itself; 2 the
/// listener asked for it. 2 with no [`pending_theme`] is the end of the song, asked for with [`finish`].
#[unsafe(no_mangle)]
pub extern "C" fn pending_by() -> u32 {
    STATE.with_borrow(|s| s.as_ref().map_or(0, |st| st.controls.coming().by.number()))
}

/// Where in the song the scene that plays is left for the pending change, in frames, or -1 when that is not known. Take
/// away the audible song frame of [`presentation_ptr`] and what is left is still heard before the change, in frames of
/// the song (48,000 a second).
#[unsafe(no_mangle)]
pub extern "C" fn pending_song_frame() -> f64 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .and_then(|st| st.controls.coming().song_frame)
            .map_or(-1.0, |frame| frame as f64)
    })
}

/// Sets master gain in dB.
#[unsafe(no_mangle)]
pub extern "C" fn set_gain_db(db: f32) {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.set_gain_db(db);
        }
    });
}

/// Pauses or resumes playback.
#[unsafe(no_mangle)]
pub extern "C" fn set_paused(paused: bool) {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.set_paused(paused);
        }
    });
}

/// Latest linear peak meter value.
#[unsafe(no_mangle)]
pub extern "C" fn meter_peak() -> f32 {
    STATE.with_borrow(|s| s.as_ref().map_or(0.0, |st| st.controls.meters.peak()))
}

/// Latest linear RMS meter value.
#[unsafe(no_mangle)]
pub extern "C" fn meter_rms() -> f32 {
    STATE.with_borrow(|s| s.as_ref().map_or(0.0, |st| st.controls.meters.rms()))
}

/// Selects a runtime Rune Charm (`0` = Original Mix, `1` = Beatrify, `2` = Voice Overlay,
/// `3` = Hostile Stall, `4` = Pocket Dub, `5` = Deep Work Focus). One that the song's artist does not allow is refused,
/// and the Original Mix plays: ask [`charm_allowed`] before it is offered.
#[unsafe(no_mangle)]
pub extern "C" fn set_charm_mode(mode: u32) {
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s {
            st.charm.set_mode(CharmMode::from_code(mode));
        }
    });
}

/// Whether the song's artist allows this Rune Charm (the numbers of [`set_charm_mode`]). Ask it after every start.
#[unsafe(no_mangle)]
pub extern "C" fn charm_allowed(mode: u32) -> bool {
    STATE.with_borrow(|s| {
        s.as_ref()
            .is_none_or(|st| st.charm.allows(CharmMode::from_code(mode)))
    })
}

/// Number of normalized (`0.0..=1.0`) macro dials exposed by the currently selected Rune Charm (`0..=4`).
#[unsafe(no_mangle)]
pub extern "C" fn charm_macro_count() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .map_or(0, |st| st.charm.macro_specs().len() as u32)
    })
}

/// Current normalized (`0.0..=1.0`) value of macro dial `index` on the active Rune Charm,
/// or `-1.0` when `index` is out of range or before start.
#[unsafe(no_mangle)]
pub extern "C" fn charm_macro_value(index: u32) -> f32 {
    let Ok(slot) = u8::try_from(index) else {
        return -1.0;
    };
    STATE.with_borrow(|s| {
        s.as_ref()
            .and_then(|st| st.charm.macro_param(slot))
            .unwrap_or(-1.0)
    })
}

/// Sets macro dial `index` on the active Rune Charm to `normalized` (`0.0..=1.0`, clamped).
/// Returns `false` if non-finite, out of range for the active Charm, or before start.
#[unsafe(no_mangle)]
pub extern "C" fn set_charm_macro(index: u32, normalized: f32) -> bool {
    let Ok(slot) = u8::try_from(index) else {
        return false;
    };
    STATE.with_borrow_mut(|s| {
        s.as_mut()
            .is_some_and(|st| st.charm.set_macro_param(slot, normalized))
    })
}

/// Resets all macro dials on the active Rune Charm to their default positions.
#[unsafe(no_mangle)]
pub extern "C" fn reset_charm_macros() {
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s {
            st.charm.reset_macro_params();
        }
    });
}

/// Toggles the 50 ms clickless Original Mix bypass (`true` = Original Mix, `false` = active Charm).
#[unsafe(no_mangle)]
pub extern "C" fn set_charm_original_mix(bypass: bool) {
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s {
            st.charm.set_original_mix_bypass(bypass);
        }
    });
}

/// Says how many frames after it is rendered a sample is heard: `AudioContext.outputLatency` and `baseLatency` together,
/// times the sample rate. Say it again when it changes, and after every start.
#[unsafe(no_mangle)]
pub extern "C" fn set_output_latency_frames(frames: u32) {
    STATE.with_borrow(|s| {
        if let Some(st) = s {
            st.controls.set_output_latency_frames(Some(frames));
        }
    });
}

/// What is heard now, one output latency behind what was rendered, as 10 doubles: the sample rate, frames rendered, the
/// latency in frames and in nanoseconds, whether it is known (1 or 0), the audible frame, where in the song that is,
/// its scene (-1 if none), its time in nanoseconds of audio, and when the call began, in nanoseconds of rendered audio.
/// The values hold until the next call. Null before start.
#[unsafe(no_mangle)]
pub extern "C" fn presentation_ptr() -> *const f64 {
    STATE.with_borrow_mut(|s| {
        let Some(st) = s.as_mut() else {
            return core::ptr::null();
        };
        let clock = st.controls.presentation();
        st.clock = [
            f64::from(clock.sample_rate_hz),
            clock.rendered_frames as f64,
            f64::from(clock.output_latency_frames),
            clock.output_latency_ns as f64,
            f64::from(u8::from(clock.latency_known)),
            clock.audible_frame as f64,
            clock.audible_song_frame as f64,
            clock.audible_scene.map_or(-1.0, |scene| f64::from(scene.0)),
            clock.presentation_time_ns as f64,
            clock.host_ns as f64,
        ];
        st.clock.as_ptr()
    })
}

/// Current Rune Charm transport badge code (`0` = `ORIGINAL MIX`, `1` = `CHARM ACTIVE`, `2` = `CHARM SHED`).
#[unsafe(no_mangle)]
pub extern "C" fn charm_badge() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .map_or(0, |st| u32::from(st.charm.badge().code()))
    })
}

/// Current `CharmQualityTier` code (`0` = Full, `1` = Reduced, `2` = ShedOverlays, `3` = BypassDsp).
#[unsafe(no_mangle)]
pub extern "C" fn charm_quality_tier() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .map_or(0, |st| st.charm.status().quality_tier as u32)
    })
}

/// Count of audio blocks where `CharmHost` shed overlays or DSP to protect Tier-0 `.sasplay` playback.
#[unsafe(no_mangle)]
pub extern "C" fn charm_protected_blocks() -> u32 {
    STATE.with_borrow(|s| {
        s.as_ref().map_or(0, |st| {
            u32::try_from(st.charm.status().protected_blocks).unwrap_or(u32::MAX)
        })
    })
}
