//! Zero-bundler `wasm32-unknown-unknown` AudioWorklet exports for Minstrel.
#![deny(clippy::print_stderr, clippy::print_stdout)]

use std::cell::RefCell;
use std::sync::Arc;

use aethergate_web::WebRunner;
use minstrel_engine::{AudioClip, MinstrelControls, MinstrelProcess, SegmentBank};
use orrery_time::{Grid, MeterChange, PPQ, TempoChange, TempoMap};
use scriptorium_codec::qoa;
use wayfinder::{
    BridgeId, BridgeSpec, SyncRule, ThemeId, ThemeSpec, TransitionEdge, TransitionGraph,
    TransitionKind,
};

const MAX_FRAMES: usize = 128;

struct WebState {
    runner: WebRunner,
    controls: Arc<MinstrelControls>,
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
    STATE.set(Some(WebState { runner, controls }));
    true
}

/// Renders `frames` (`<= 128`) into the planar output buffers.
#[unsafe(no_mangle)]
pub extern "C" fn process(frames: usize) {
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s {
            st.runner.render_quantum(frames.min(MAX_FRAMES));
        }
    });
}

/// Pointer to planar output channel `ch` (`0` = L, `1` = R).
#[unsafe(no_mangle)]
pub extern "C" fn output_ptr(ch: usize) -> *const f32 {
    STATE.with_borrow(|s| {
        s.as_ref()
            .and_then(|st| st.runner.planar_out_channel(ch, MAX_FRAMES))
            .map_or(core::ptr::null(), |slice| slice.as_ptr())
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
