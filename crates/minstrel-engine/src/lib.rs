//! `minstrel-engine`: headless 6-platform audio player engine built on Signals & Sorcery Rust components.
//!
//! Wires `aethergate`, `scriptorium-codec`, `cantrips`, `orrery-time`, and `wayfinder` into a single
//! `aethergate::Process` that runs identically on macOS, Windows, Linux, Web/WASM (`aethergate-web`),
//! iOS (`aethergate-ios`), and Android (`aethergate-android`).
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use aethergate::{Granted, Io, Process};
use cantrips::biquad::{Biquad, BiquadConfig};
use cantrips::delay::{DelayConfig, StereoDelay};
use cantrips::gain::{Gain, GainConfig};
use cantrips::limiter::{Limiter, LimiterConfig};
use cantrips::meter::peak_and_mean_square;
use orrery_time::{Grid, MeterChange, TempoChange, TempoMap};
use procession::{Body as ProcessionBody, LaneId, Player as ProcessionPlayer, RegionId, SourcePos};
use runepact::{SasplayManifest, SyncMode, TransitionKindSpec};
use scriptorium_codec::{decode as decode_wav_aiff, qoa};
use wayfinder::{
    BridgeId, BridgeSpec, Director, DirectorAction, SegmentRef, SyncRule, ThemeId, ThemeSpec,
    TransitionEdge, TransitionGraph, TransitionKind,
};

/// Errors returned when loading audio or configuring Minstrel.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlayerError {
    /// Failed to decode WAV/AIFF/QOA audio bytes.
    Decode(String),
    /// Audio clip has zero frames or zero channels.
    EmptyAudio,
    /// Invalid `.sasplay` interactive manifest or transition graph.
    Contract(String),
}

impl fmt::Display for PlayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlayerError::Decode(msg) => write!(f, "audio decode error: {msg}"),
            PlayerError::EmptyAudio => write!(f, "audio clip has no frames or channels"),
            PlayerError::Contract(msg) => write!(f, "interactive contract error: {msg}"),
        }
    }
}

impl std::error::Error for PlayerError {}

/// Decoded planar `f32` audio clip ready for lock-free playback.
#[derive(Clone, Debug)]
pub struct AudioClip {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Planar `f32` channels (1 or 2 channels).
    pub channels: Vec<Vec<f32>>,
    /// Total frames per channel.
    pub frames: usize,
}

impl AudioClip {
    /// Wraps already-decoded planar `f32` channels.
    pub fn from_planar(sample_rate: u32, channels: Vec<Vec<f32>>) -> Result<Self, PlayerError> {
        let frames = channels.first().map_or(0, Vec::len);
        if channels.is_empty() || frames == 0 || channels.iter().any(|c| c.len() != frames) {
            return Err(PlayerError::EmptyAudio);
        }
        Ok(Self {
            sample_rate,
            channels,
            frames,
        })
    }

    /// Decodes WAV, RF64, AIFF, or QOA bytes using `scriptorium-codec`.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, PlayerError> {
        if bytes.len() >= 4 && &bytes[0..4] == b"qoaf" {
            let decoded = qoa::decode_qoa(bytes).map_err(|e| PlayerError::Decode(e.to_string()))?;
            return Self::from_planar(decoded.header.sample_rate, decoded.channels);
        }
        let sound = decode_wav_aiff(bytes, 2).map_err(|e| PlayerError::Decode(e.to_string()))?;
        let mut channels = Vec::with_capacity(usize::from(sound.header.format.channels));
        for ch in 0..usize::from(sound.header.format.channels) {
            channels.push(sound.channel(ch).to_vec());
        }
        Self::from_planar(sound.header.format.sample_rate.round() as u32, channels)
    }

    #[inline]
    fn sample_stereo(&self, frame: usize) -> (f32, f32) {
        if frame >= self.frames {
            return (0.0, 0.0);
        }
        let l = self.channels[0][frame];
        let r = if self.channels.len() > 1 {
            self.channels[1][frame]
        } else {
            l
        };
        (l, r)
    }
}

/// Lock-free atomic meter snapshot shared between the audio thread and any UI/lock-screen thread.
#[derive(Debug, Default)]
pub struct MeterSnapshot {
    peak_bits: AtomicU32,
    rms_bits: AtomicU32,
}

impl MeterSnapshot {
    /// Reads the latest linear peak amplitude (`0.0..`).
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak_bits.load(Ordering::Relaxed))
    }

    /// Reads the latest linear RMS amplitude (`0.0..`).
    pub fn rms(&self) -> f32 {
        f32::from_bits(self.rms_bits.load(Ordering::Relaxed))
    }

    #[inline]
    fn store(&self, peak: f32, rms: f32) {
        self.peak_bits.store(peak.to_bits(), Ordering::Relaxed);
        self.rms_bits.store(rms.to_bits(), Ordering::Relaxed);
    }
}

/// Shared control state for Minstrel (lock-free across threads).
#[derive(Debug)]
pub struct MinstrelControls {
    /// Gain in dB (stored as `f32::to_bits`).
    gain_db_bits: AtomicU32,
    /// Whether playback is paused.
    paused: AtomicBool,
    /// Pending interactive transition target (`u32::MAX` = none).
    pending_theme: AtomicU32,
    /// Live peak/RMS meters.
    pub meters: MeterSnapshot,
}

impl Default for MinstrelControls {
    fn default() -> Self {
        Self {
            gain_db_bits: AtomicU32::new(0.0f32.to_bits()),
            paused: AtomicBool::new(false),
            pending_theme: AtomicU32::new(u32::MAX),
            meters: MeterSnapshot::default(),
        }
    }
}

impl MinstrelControls {
    /// Sets master output gain in decibels (`-100.0..=12.0`).
    pub fn set_gain_db(&self, db: f32) {
        self.gain_db_bits.store(db.to_bits(), Ordering::Relaxed);
    }

    /// Pauses or resumes playback.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Requests a bar/beat-quantized transition to `theme` (for interactive mode).
    pub fn request_theme(&self, theme: ThemeId) {
        self.pending_theme.store(theme.0, Ordering::Relaxed);
    }
}

/// Lock-free per-stem mixer controls (mute, solo, linear gain).
#[derive(Debug)]
pub struct StemControl {
    mute: AtomicBool,
    solo: AtomicBool,
    gain_bits: AtomicU32,
}

impl Default for StemControl {
    fn default() -> Self {
        Self {
            mute: AtomicBool::new(false),
            solo: AtomicBool::new(false),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
        }
    }
}

impl StemControl {
    /// Mutes or unmutes this stem.
    pub fn set_mute(&self, muted: bool) {
        self.mute.store(muted, Ordering::Relaxed);
    }

    /// Solos or un-solos this stem.
    pub fn set_solo(&self, soloed: bool) {
        self.solo.store(soloed, Ordering::Relaxed);
    }

    /// Sets linear stem gain (`0.0..=2.0`).
    pub fn set_gain(&self, gain: f32) {
        self.gain_bits
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    fn is_muted(&self) -> bool {
        self.mute.load(Ordering::Relaxed)
    }

    #[inline]
    fn is_solo(&self) -> bool {
        self.solo.load(Ordering::Relaxed)
    }

    #[inline]
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }
}

/// A single stem track in a Stage 2 multi-stem arrangement.
#[derive(Clone, Debug)]
pub struct StemTrack {
    /// Decoded stereo/mono stem clip.
    pub clip: Arc<AudioClip>,
    /// Lock-free mixer controls for this stem.
    pub control: Arc<StemControl>,
}

/// Maps `SegmentRef`s to decoded `AudioClip`s for nonlinear playback.
#[derive(Clone, Debug, Default)]
pub struct SegmentBank {
    themes: BTreeMap<ThemeId, Arc<AudioClip>>,
    bridges: BTreeMap<BridgeId, Arc<AudioClip>>,
}

impl SegmentBank {
    /// Registers a theme audio clip.
    pub fn insert_theme(&mut self, id: ThemeId, clip: Arc<AudioClip>) {
        self.themes.insert(id, clip);
    }

    /// Registers a transition bridge audio clip.
    pub fn insert_bridge(&mut self, id: BridgeId, clip: Arc<AudioClip>) {
        self.bridges.insert(id, clip);
    }

    fn get(&self, seg: SegmentRef) -> Option<&Arc<AudioClip>> {
        match seg {
            SegmentRef::Theme(id) => self.themes.get(&id),
            SegmentRef::Bridge(id) => self.bridges.get(&id),
        }
    }
}

/// Maps `Procession` regions and lanes to decoded `AudioClip`s and `StemControl`s for timeline arrangement playback.
#[derive(Clone, Debug, Default)]
pub struct ArrangementBank {
    regions: BTreeMap<RegionId, Arc<AudioClip>>,
    lanes: BTreeMap<LaneId, Arc<StemControl>>,
}

impl ArrangementBank {
    /// Registers an audio clip for a `Procession` region ID.
    pub fn insert_region(&mut self, id: RegionId, clip: Arc<AudioClip>) {
        self.regions.insert(id, clip);
    }

    /// Registers mixer controls for a `Procession` lane ID.
    pub fn insert_lane(&mut self, id: LaneId, control: Arc<StemControl>) {
        self.lanes.insert(id, control);
    }
}

#[derive(Clone)]
struct ActiveArrangementRegion {
    lane: LaneId,
    region: RegionId,
    clip: Arc<AudioClip>,
    control: Option<Arc<StemControl>>,
    source_pos: usize,
}

#[derive(Clone)]
struct ActiveVoice {
    segment: SegmentRef,
    clip: Arc<AudioClip>,
    start_frame: u64,
    source_offset: u64,
    stop_frame: Option<u64>,
    tail_frames: u64,
}

enum EngineMode {
    Linear {
        clip: Arc<AudioClip>,
        looping: bool,
        cursor: usize,
    },
    MultiStem {
        stems: Vec<StemTrack>,
        looping: bool,
        cursor: usize,
    },
    Interactive {
        director: Box<Director>,
        bank: SegmentBank,
        voices: Vec<ActiveVoice>,
        actions: Vec<DirectorAction>,
        frame_cursor: u64,
    },
    Arrangement {
        player: Box<ProcessionPlayer>,
        bank: ArrangementBank,
        active: Vec<ActiveArrangementRegion>,
        block_events: Vec<(u32, ProcessionBody)>,
        frame_cursor: u64,
    },
}

/// Optional master FX chain (`Cantrips` `Biquad` EQ/filter + `StereoDelay`) applied before the master limiter.
#[derive(Clone, Copy, Debug, Default)]
pub struct MasterFxConfig {
    /// Optional stereo-linked parametric EQ/filter applied per channel.
    pub biquad: Option<BiquadConfig>,
    /// Optional stereo feedback delay applied before master gain/limiter.
    pub delay: Option<DelayConfig>,
}

/// Audio-thread `aethergate::Process` for Minstrel.
pub struct MinstrelProcess {
    mode: EngineMode,
    controls: Arc<MinstrelControls>,
    fx_config: MasterFxConfig,
    eq_l: Option<Biquad>,
    eq_r: Option<Biquad>,
    delay: Option<StereoDelay>,
    gain: Option<Gain>,
    limiter: Option<Limiter>,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl MinstrelProcess {
    /// Creates a Stage 1 simple audio player process.
    pub fn new_linear(
        clip: Arc<AudioClip>,
        looping: bool,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        Self {
            mode: EngineMode::Linear {
                clip,
                looping,
                cursor: 0,
            },
            controls,
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: Vec::new(),
            scratch_r: Vec::new(),
        }
    }

    /// Creates a Stage 2 multi-stem audio player process with per-stem mute/solo/gain.
    pub fn new_multistem(
        stems: Vec<StemTrack>,
        looping: bool,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        Self {
            mode: EngineMode::MultiStem {
                stems,
                looping,
                cursor: 0,
            },
            controls,
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: Vec::new(),
            scratch_r: Vec::new(),
        }
    }

    /// Creates a Stage 3 nonlinear interactive/autonomous player process.
    pub fn new_interactive(
        graph: TransitionGraph,
        bank: SegmentBank,
        seed: u64,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        Self {
            mode: EngineMode::Interactive {
                director: Box::new(Director::new(graph, seed)),
                bank,
                voices: Vec::with_capacity(16),
                actions: Vec::with_capacity(32),
                frame_cursor: 0,
            },
            controls,
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: Vec::new(),
            scratch_r: Vec::new(),
        }
    }

    /// Creates a `Procession` timeline arrangement player process.
    pub fn new_arrangement(
        player: ProcessionPlayer,
        bank: ArrangementBank,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        Self {
            mode: EngineMode::Arrangement {
                player: Box::new(player),
                bank,
                active: Vec::with_capacity(64),
                block_events: Vec::with_capacity(128),
                frame_cursor: 0,
            },
            controls,
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: Vec::new(),
            scratch_r: Vec::new(),
        }
    }

    /// Configures optional master FX (`Biquad` + `StereoDelay`) allocated during `prepare()`.
    pub fn with_master_fx(mut self, fx: MasterFxConfig) -> Self {
        self.fx_config = fx;
        self
    }

    /// Parses and validates a `.sasplay` v1 JSON manifest, loads its assets via `load_asset`,
    /// and constructs an interactive [`MinstrelProcess`] ready for playback or offline export.
    pub fn from_sasplay_manifest(
        manifest_json: &str,
        rate: u32,
        seed: u64,
        controls: Arc<MinstrelControls>,
        mut load_asset: impl FnMut(&str) -> Result<Arc<AudioClip>, PlayerError>,
    ) -> Result<SasplayBundle, PlayerError> {
        let manifest = SasplayManifest::parse_and_validate(manifest_json)
            .map_err(|e| PlayerError::Contract(e.to_string()))?;

        let mut theme_ids = BTreeMap::new();
        for (idx, name) in manifest.themes.keys().enumerate() {
            theme_ids.insert(name.clone(), ThemeId((idx + 1) as u32));
        }
        let initial_id = *theme_ids
            .get(&manifest.initial_theme)
            .ok_or_else(|| PlayerError::Contract("missing initial theme".into()))?;

        let mut bank = SegmentBank::default();
        let mut theme_specs = Vec::with_capacity(manifest.themes.len());
        let mut theme_maps = BTreeMap::new();

        for (name, spec) in &manifest.themes {
            let id = theme_ids[name];
            let millibpm = (spec.bpm * 1000.0).round().max(1.0) as u32;
            let map = Arc::new(
                TempoMap::new(
                    rate,
                    &[TempoChange::new(0, millibpm)],
                    &[MeterChange::new(
                        0,
                        spec.meter.numerator as u16,
                        spec.meter.denominator as u16,
                    )],
                )
                .map_err(|e| PlayerError::Contract(format!("tempo map for '{name}': {e}")))?,
            );
            theme_maps.insert(id, Arc::clone(&map));

            let mut loaded_stems = Vec::with_capacity(spec.stems.len());
            for stem in &spec.stems {
                loaded_stems.push(load_asset(&stem.uri)?);
            }
            let combined = mix_theme_stems(rate, &loaded_stems)?;
            bank.insert_theme(id, combined);

            theme_specs.push(ThemeSpec {
                id,
                tempo_map: map,
                length_ticks: spec.length_ticks as i64,
                exit_cues: spec.exit_cues.iter().map(|&t| t as i64).collect(),
                post_exit_tail_frames: spec.post_exit_tail_frames,
                default_sync: map_sync_mode(spec.default_sync),
                autonomous: None,
            });
        }

        let mut bridge_specs = Vec::new();
        let mut edges = Vec::with_capacity(manifest.transitions.len());
        let mut next_bridge_id = 1u32;

        for edge in &manifest.transitions {
            let from = theme_ids[&edge.from];
            let to = theme_ids[&edge.to];
            let kind = match edge.kind {
                TransitionKindSpec::Bridge => {
                    let uri = edge
                        .bridge_uri
                        .as_deref()
                        .ok_or_else(|| PlayerError::Contract("missing bridgeUri".into()))?;
                    let bid = BridgeId(next_bridge_id);
                    next_bridge_id += 1;
                    bank.insert_bridge(bid, load_asset(uri)?);
                    bridge_specs.push(BridgeSpec {
                        id: bid,
                        tempo_map: Arc::clone(&theme_maps[&from]),
                        length_ticks: edge.length_ticks.unwrap_or(1) as i64,
                        pre_entry_ticks: edge.pre_entry_ticks as i64,
                        post_exit_tail_frames: 0,
                    });
                    TransitionKind::Bridge(bid)
                }
                TransitionKindSpec::Crossfade => TransitionKind::Crossfade {
                    crossfade_frames: edge.crossfade_frames,
                },
            };
            edges.push(TransitionEdge {
                from,
                to,
                sync: edge.sync.map(map_sync_mode),
                kind,
            });
        }

        let graph = TransitionGraph::new(initial_id, theme_specs, bridge_specs, edges, vec![])
            .map_err(|e| PlayerError::Contract(format!("transition graph: {e:?}")))?;

        Ok(SasplayBundle {
            process: Self::new_interactive(graph, bank, seed, controls),
            theme_ids,
        })
    }
}

/// Loaded `.sasplay` interactive bundle with resolved [`ThemeId`]s for triggering transitions.
pub struct SasplayBundle {
    /// Interactive audio process ready for [`aethergate`] or [`aethergate_web`].
    pub process: MinstrelProcess,
    /// Mapping from manifest theme keys to numeric [`ThemeId`]s.
    pub theme_ids: BTreeMap<String, ThemeId>,
}

fn map_sync_mode(mode: SyncMode) -> SyncRule {
    match mode {
        SyncMode::Immediate => SyncRule::Immediate,
        SyncMode::Beat => SyncRule::Grid(Grid::Beat),
        SyncMode::Bar => SyncRule::Grid(Grid::Bar),
        SyncMode::ThemeEnd => SyncRule::ThemeEnd,
        SyncMode::NextCue => SyncRule::NextCue,
    }
}

fn mix_theme_stems(rate: u32, stems: &[Arc<AudioClip>]) -> Result<Arc<AudioClip>, PlayerError> {
    if stems.len() == 1 {
        return Ok(Arc::clone(&stems[0]));
    }
    let frames = stems.iter().map(|s| s.frames).max().unwrap_or(0);
    if frames == 0 {
        return Err(PlayerError::EmptyAudio);
    }
    let mut left = vec![0.0f32; frames];
    let mut right = vec![0.0f32; frames];
    for stem in stems {
        for i in 0..stem.frames {
            let (sl, sr) = stem.sample_stereo(i);
            left[i] += sl;
            right[i] += sr;
        }
    }
    Ok(Arc::new(AudioClip::from_planar(rate, vec![left, right])?))
}

impl Process for MinstrelProcess {
    fn prepare(&mut self, granted: &Granted) {
        let rate = granted.rate.max(8_000);
        let max_frames = (granted.max_frames_per_call as usize).max(128);
        self.eq_l = self
            .fx_config
            .biquad
            .map(|cfg| Biquad::new(f64::from(rate), cfg));
        self.eq_r = self
            .fx_config
            .biquad
            .map(|cfg| Biquad::new(f64::from(rate), cfg));
        self.delay = self
            .fx_config
            .delay
            .map(|cfg| StereoDelay::new(cfg.delay_samples.max(1), cfg));
        self.gain = Gain::new(rate, 2, GainConfig::default()).ok();
        self.limiter = Limiter::new(rate, 2, LimiterConfig::SAFETY).ok();
        self.scratch_l.resize(max_frames, 0.0);
        self.scratch_r.resize(max_frames, 0.0);
    }

    fn process(&mut self, io: &mut Io<'_>) {
        let frames = io.frames;
        if self.controls.paused.load(Ordering::Relaxed) || frames == 0 {
            io.output.fill(0.0);
            self.controls.meters.store(0.0, 0.0);
            return;
        }

        if self.scratch_l.len() < frames {
            // Defensive cap if host exceeds max_frames_per_call without split
            io.output.fill(0.0);
            return;
        }
        let l = &mut self.scratch_l[..frames];
        let r = &mut self.scratch_r[..frames];
        l.fill(0.0);
        r.fill(0.0);

        match &mut self.mode {
            EngineMode::Linear {
                clip,
                looping,
                cursor,
            } => {
                for i in 0..frames {
                    if *cursor >= clip.frames {
                        if *looping && clip.frames > 0 {
                            *cursor = 0;
                        } else {
                            break;
                        }
                    }
                    let (sl, sr) = clip.sample_stereo(*cursor);
                    l[i] = sl;
                    r[i] = sr;
                    *cursor += 1;
                }
            }
            EngineMode::MultiStem {
                stems,
                looping,
                cursor,
            } => {
                let max_frames = stems.iter().map(|s| s.clip.frames).max().unwrap_or(0);
                let any_solo = stems.iter().any(|s| s.control.is_solo());
                for i in 0..frames {
                    if *cursor >= max_frames {
                        if *looping && max_frames > 0 {
                            *cursor = 0;
                        } else {
                            break;
                        }
                    }
                    let mut sum_l = 0.0f32;
                    let mut sum_r = 0.0f32;
                    for stem in stems.iter() {
                        let active = if any_solo {
                            stem.control.is_solo()
                        } else {
                            !stem.control.is_muted()
                        };
                        if active {
                            let g = stem.control.gain();
                            let (sl, sr) = stem.clip.sample_stereo(*cursor);
                            sum_l += sl * g;
                            sum_r += sr * g;
                        }
                    }
                    l[i] = sum_l;
                    r[i] = sum_r;
                    *cursor += 1;
                }
            }
            EngineMode::Interactive {
                director,
                bank,
                voices,
                actions,
                frame_cursor,
            } => {
                let target = self.controls.pending_theme.swap(u32::MAX, Ordering::AcqRel);
                if target != u32::MAX {
                    let _ = director.request_transition(ThemeId(target), *frame_cursor);
                }
                actions.clear();
                let block_end = *frame_cursor + frames as u64;
                director.advance_to(block_end, actions);

                for act in actions.drain(..) {
                    match act {
                        DirectorAction::StartSegment {
                            segment,
                            at_frame,
                            source_offset_frames,
                        } => {
                            if let Some(clip) = bank.get(segment) {
                                voices.push(ActiveVoice {
                                    segment,
                                    clip: Arc::clone(clip),
                                    start_frame: at_frame,
                                    source_offset: source_offset_frames,
                                    stop_frame: None,
                                    tail_frames: 0,
                                });
                            }
                        }
                        DirectorAction::StopSegment {
                            segment,
                            at_frame,
                            tail_frames,
                        } => {
                            for v in voices.iter_mut() {
                                if v.segment == segment && v.stop_frame.is_none() {
                                    v.stop_frame = Some(at_frame);
                                    v.tail_frames = tail_frames;
                                }
                            }
                        }
                        DirectorAction::SetMacroParam { .. } | _ => {}
                    }
                }

                for i in 0..frames {
                    let f = *frame_cursor + i as u64;
                    let mut sum_l = 0.0f32;
                    let mut sum_r = 0.0f32;
                    for v in voices.iter() {
                        if f < v.start_frame {
                            continue;
                        }
                        let mut env = 1.0f32;
                        if let Some(stop) = v.stop_frame
                            && f >= stop
                        {
                            if v.tail_frames == 0 || f >= stop + v.tail_frames {
                                continue;
                            }
                            let elapsed = (f - stop) as f32;
                            env = (1.0 - elapsed / v.tail_frames as f32).clamp(0.0, 1.0);
                        }
                        let clip_pos = (v.source_offset + (f - v.start_frame)) as usize;
                        let (sl, sr) = v.clip.sample_stereo(clip_pos);
                        sum_l += sl * env;
                        sum_r += sr * env;
                    }
                    l[i] = sum_l;
                    r[i] = sum_r;
                }

                voices.retain(|v| match v.stop_frame {
                    Some(stop) => block_end < stop + v.tail_frames,
                    None => true,
                });
                *frame_cursor = block_end;
            }
            EngineMode::Arrangement {
                player,
                bank,
                active,
                block_events,
                frame_cursor,
            } => {
                block_events.clear();
                player.render(*frame_cursor, frames as u32, &mut |offset, ev| {
                    block_events.push((offset, ev.body));
                });

                let mut ev_idx = 0usize;
                let any_solo = bank.lanes.values().any(|c| c.is_solo());
                for i in 0..frames {
                    let sample_off = i as u32;
                    while ev_idx < block_events.len() && block_events[ev_idx].0 <= sample_off {
                        match block_events[ev_idx].1 {
                            ProcessionBody::RegionStart {
                                lane,
                                region,
                                source: SourcePos::Frame(sf),
                                ..
                            } => {
                                if let Some(clip) = bank.regions.get(&region) {
                                    active.retain(|r| !(r.lane == lane && r.region == region));
                                    active.push(ActiveArrangementRegion {
                                        lane,
                                        region,
                                        clip: Arc::clone(clip),
                                        control: bank.lanes.get(&lane).cloned(),
                                        source_pos: sf.whole as usize,
                                    });
                                }
                            }
                            ProcessionBody::LoopWrap {
                                lane,
                                region,
                                source: SourcePos::Frame(sf),
                            } => {
                                for r in active.iter_mut() {
                                    if r.lane == lane && r.region == region {
                                        r.source_pos = sf.whole as usize;
                                    }
                                }
                            }
                            ProcessionBody::RegionStop { lane, region, .. } => {
                                active.retain(|r| !(r.lane == lane && r.region == region));
                            }
                            _ => {}
                        }
                        ev_idx += 1;
                    }

                    let mut sum_l = 0.0f32;
                    let mut sum_r = 0.0f32;
                    for r in active.iter_mut() {
                        let (active_lane, g) = match &r.control {
                            Some(ctrl) => {
                                let enabled = if any_solo {
                                    ctrl.is_solo()
                                } else {
                                    !ctrl.is_muted()
                                };
                                (enabled, ctrl.gain())
                            }
                            None => (!any_solo, 1.0),
                        };
                        if active_lane {
                            let (sl, sr) = r.clip.sample_stereo(r.source_pos);
                            sum_l += sl * g;
                            sum_r += sr * g;
                        }
                        r.source_pos += 1;
                    }
                    l[i] = sum_l;
                    r[i] = sum_r;
                }
                *frame_cursor += frames as u64;
            }
        }

        if let Some(eq_l) = &mut self.eq_l {
            eq_l.process_block(l);
        }
        if let Some(eq_r) = &mut self.eq_r {
            eq_r.process_block(r);
        }
        if let Some(delay) = &mut self.delay {
            for i in 0..frames {
                let (dl, dr) = delay.process_sample(l[i], r[i]);
                l[i] = dl;
                r[i] = dr;
            }
        }

        let gain_db = f32::from_bits(self.controls.gain_db_bits.load(Ordering::Relaxed));
        if let Some(gain) = &mut self.gain {
            gain.set_level_db(gain_db);
            let _ = gain.process(&mut [l, r]);
        }
        if let Some(limiter) = &mut self.limiter {
            let _ = limiter.process(&mut [l, r]);
        }

        let (pl, msl) = peak_and_mean_square(l);
        let (pr, msr) = peak_and_mean_square(r);
        self.controls
            .meters
            .store(pl.max(pr), ((msl + msr) * 0.5).sqrt());

        for i in 0..frames {
            let base = i * io.channels;
            if io.channels >= 1 {
                io.output[base] = l[i];
            }
            if io.channels >= 2 {
                io.output[base + 1] = r[i];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use aethergate::Offline;
    use aethergate_web::WebRunner;
    use orrery_time::{Grid, MeterChange, PPQ, TempoChange, TempoMap};
    use wayfinder::{BridgeSpec, SyncRule, ThemeSpec, TransitionEdge, TransitionKind};

    use super::*;

    #[test]
    fn simple_qoa_playback_and_web_runner_quantum() {
        let rate = 48_000u32;
        let samples: Vec<f32> = (0..4_096)
            .map(|i| 0.5 * (i as f32 * 440.0 / rate as f32 * std::f32::consts::TAU).sin())
            .collect();
        let qoa_bytes = qoa::encode_qoa(&[&samples, &samples], rate).unwrap();
        let clip = Arc::new(AudioClip::decode_bytes(&qoa_bytes).unwrap());

        let controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_linear(clip, true, Arc::clone(&controls));

        // Render via WebRunner (128-frame AudioWorklet quantum)
        let mut web = WebRunner::new(Box::new(proc), rate, 2, 128);
        assert_eq!(web.render_quantum(128), 128);
        assert!(controls.meters.peak() > 0.05);
        assert!(
            web.planar_out_channel(0, 128)
                .unwrap()
                .iter()
                .any(|&s| s.abs() > 0.05)
        );
    }

    #[test]
    fn interactive_three_theme_qoa_offline_render() {
        let rate = 48_000u32;
        let map = Arc::new(
            TempoMap::new(
                rate,
                &[TempoChange::new(0, 120_000)],
                &[MeterChange::new(0, 4, 4)],
            )
            .unwrap(),
        );
        // 1 bar = 96_000 frames at 120 bpm / 48 kHz
        let one_bar_ticks = 4 * PPQ;
        let tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.3 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };

        let mut bank = SegmentBank::default();
        bank.insert_theme(ThemeId(1), tone(220.0, 96_000));
        bank.insert_theme(ThemeId(2), tone(330.0, 96_000));
        bank.insert_bridge(BridgeId(10), tone(440.0, 48_000));

        let graph = TransitionGraph::new(
            ThemeId(1),
            vec![
                ThemeSpec {
                    id: ThemeId(1),
                    tempo_map: map.clone(),
                    length_ticks: one_bar_ticks,
                    exit_cues: vec![],
                    post_exit_tail_frames: 4_800,
                    default_sync: SyncRule::Grid(Grid::Bar),
                    autonomous: None,
                },
                ThemeSpec {
                    id: ThemeId(2),
                    tempo_map: map.clone(),
                    length_ticks: one_bar_ticks,
                    exit_cues: vec![],
                    post_exit_tail_frames: 4_800,
                    default_sync: SyncRule::Grid(Grid::Bar),
                    autonomous: None,
                },
            ],
            vec![BridgeSpec {
                id: BridgeId(10),
                tempo_map: map,
                length_ticks: 2 * PPQ,
                pre_entry_ticks: 0,
                post_exit_tail_frames: 2_400,
            }],
            vec![TransitionEdge {
                from: ThemeId(1),
                to: ThemeId(2),
                sync: None,
                kind: TransitionKind::Bridge(BridgeId(10)),
            }],
            vec![],
        )
        .unwrap();

        let controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_interactive(graph, bank, 1, Arc::clone(&controls));
        let mut offline = Offline::new(rate, 2, 512, Box::new(proc));

        // Request transition to Theme 2 mid-bar, render 3 seconds
        controls.request_theme(ThemeId(2));
        let mut block = vec![0.0f32; 2 * 512];
        let mut max_peak = 0.0f32;
        for _ in 0..(3 * rate / 512) {
            offline.render(&mut block);
            for &s in &block {
                max_peak = max_peak.max(s.abs());
            }
        }
        assert!(
            max_peak > 0.1 && max_peak <= 0.72,
            "safety limiter ceiling held: {max_peak}"
        );
    }

    #[test]
    fn multistem_8_qoa_stems_mute_solo_and_safety_limiter_parity() {
        let rate = 48_000u32;
        let len = 4_096usize;
        let make_stem = |freq: f32| -> StemTrack {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.45 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            StemTrack {
                clip: Arc::new(AudioClip::decode_bytes(&encoded).unwrap()),
                control: Arc::new(StemControl::default()),
            }
        };

        let stems: Vec<StemTrack> = [55.0, 110.0, 220.0, 330.0, 440.0, 554.37, 659.25, 880.0]
            .into_iter()
            .map(make_stem)
            .collect();

        // 1. Solo stem 0 -> mute/unsolo behaves deterministically across 128-frame vs 512-frame
        stems[0].control.set_solo(true);
        let ctrl_a = Arc::new(MinstrelControls::default());
        let mut web = WebRunner::new(
            Box::new(MinstrelProcess::new_multistem(
                stems.clone(),
                true,
                Arc::clone(&ctrl_a),
            )),
            rate,
            2,
            128,
        );
        let mut out_a = Vec::new();
        for _ in 0..8 {
            assert_eq!(web.render_quantum(128), 128);
            out_a.extend_from_slice(web.planar_out_channel(0, 128).unwrap());
        }

        let ctrl_b = Arc::new(MinstrelControls::default());
        let mut offline = Offline::new(
            rate,
            2,
            512,
            Box::new(MinstrelProcess::new_multistem(
                stems.clone(),
                true,
                Arc::clone(&ctrl_b),
            )),
        );
        let mut out_b = Vec::new();
        let mut block = vec![0.0f32; 2 * 512];
        for _ in 0..2 {
            offline.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                out_b.push(frame[0]);
            }
        }
        assert_eq!(
            out_a, out_b,
            "8-stem solo output must match across 128 vs 512"
        );

        // 2. Un-solo all 8 stems at full scale -> safety limiter ceiling holds <= 0.72
        stems[0].control.set_solo(false);
        stems[1].control.set_mute(true);
        let mut max_peak = 0.0f32;
        for _ in 0..16 {
            offline.render(&mut block);
            for &s in &block {
                max_peak = max_peak.max(s.abs());
            }
        }
        assert!(
            max_peak > 0.2 && max_peak <= 0.72,
            "8-stem sum must stay within safety limiter ceiling: {max_peak}"
        );
    }

    #[test]
    fn procession_timeline_arrangement_export_and_parity() {
        use procession::{
            AudioId, AudioSource, Caps, Config as ProcConfig, Lane, LaneKind, PPQ as PROC_PPQ,
            Plan, PlayerCaps, Region, Sequencer, Source, TestMap, Timeline, Window,
        };

        let rate = 48_000u32;
        let encode_tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.45 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };

        // 1 bar at 120 bpm / 48 kHz = 96_000 frames.
        // Lane 1 plays a 96_000-frame clip across the full bar (0..4*PPQ).
        // Lane 2 enters at beat 3 (2*PPQ..4*PPQ = frames 48_000..96_000) with a 24_000-frame clip looped.
        let clip1 = encode_tone(220.0, 96_000);
        let clip2 = encode_tone(440.0, 24_000);

        let lane1 = LaneId(1);
        let lane2 = LaneId(2);
        let reg1 = RegionId(1);
        let reg2 = RegionId(2);
        let aud1 = AudioId(1);
        let aud2 = AudioId(2);

        let timeline = Timeline {
            lanes: vec![
                Lane::new(lane1, LaneKind::Audio).with_region(Region::new(
                    reg1,
                    0,
                    4 * PROC_PPQ,
                    Source::Audio {
                        id: aud1,
                        window: Window::at(0),
                    },
                )),
                Lane::new(lane2, LaneKind::Audio).with_region(Region::new(
                    reg2,
                    2 * PROC_PPQ,
                    2 * PROC_PPQ,
                    Source::Audio {
                        id: aud2,
                        window: Window::looped(0, 0, 24_000),
                    },
                )),
            ],
            sources: vec![
                AudioSource {
                    id: aud1,
                    frames: 96_000,
                    sample_rate: rate,
                },
                AudioSource {
                    id: aud2,
                    frames: 24_000,
                    sample_rate: rate,
                },
            ],
            ..Timeline::default()
        };

        let proc_cfg = ProcConfig::defaults(rate, 512, Caps::fitting(&timeline));
        let map = Arc::new(TestMap::new(rate, 120_000));
        let mut seq = Sequencer::new(proc_cfg, map).unwrap();
        seq.set_timeline(&timeline, 0).unwrap();
        seq.play(0).unwrap();

        let p_caps = PlayerCaps {
            queued_events: 256,
            held_notes: 16,
            lanes: 4,
        };
        let mut player_a = ProcessionPlayer::new(p_caps);
        let mut player_b = ProcessionPlayer::new(p_caps);
        let mut player_muted = ProcessionPlayer::new(p_caps);

        let mut plan = Plan::with_capacity(256);
        loop {
            plan.clear();
            let compiled = seq.compile(96_000, &mut plan).unwrap();
            for &ev in plan.events() {
                player_a.push(ev).unwrap();
                player_b.push(ev).unwrap();
                player_muted.push(ev).unwrap();
            }
            if compiled.complete {
                break;
            }
        }

        let make_bank = |mute_lane1: bool| {
            let mut bank = ArrangementBank::default();
            bank.insert_region(reg1, Arc::clone(&clip1));
            bank.insert_region(reg2, Arc::clone(&clip2));
            let c1 = Arc::new(StemControl::default());
            c1.set_mute(mute_lane1);
            bank.insert_lane(lane1, c1);
            bank.insert_lane(lane2, Arc::new(StemControl::default()));
            bank
        };

        // 1. Export via Offline (512-frame blocks) vs WebRunner (128-frame quantums) -> bit-identical parity
        let total_frames = 96_000usize;
        let mut offline = Offline::new(
            rate,
            2,
            512,
            Box::new(MinstrelProcess::new_arrangement(
                player_a,
                make_bank(false),
                Arc::new(MinstrelControls::default()),
            )),
        );
        let mut export_offline = Vec::with_capacity(total_frames);
        let mut block = vec![0.0f32; 2 * 512];
        for _ in 0..(total_frames / 512) {
            offline.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                export_offline.push(frame[0]);
            }
        }

        let mut web = WebRunner::new(
            Box::new(MinstrelProcess::new_arrangement(
                player_b,
                make_bank(false),
                Arc::new(MinstrelControls::default()),
            )),
            rate,
            2,
            128,
        );
        let mut export_web = Vec::with_capacity(total_frames);
        for _ in 0..(total_frames / 128) {
            assert_eq!(web.render_quantum(128), 128);
            export_web.extend_from_slice(web.planar_out_channel(0, 128).unwrap());
        }

        let rendered = export_offline.len().min(export_web.len());
        assert_eq!(
            export_offline[..rendered],
            export_web[..rendered],
            "Procession arrangement export must match between Offline (512) and WebRunner (128)"
        );
        let max_peak = export_offline
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_peak > 0.2 && max_peak <= 0.72,
            "arrangement export must stay within safety limiter ceiling: {max_peak}"
        );

        // 2. Mute Lane 1 -> first half (frames 0..48_000) must be silent; beat 3..4 (48_000..rendered) non-silent
        let mut offline_muted = Offline::new(
            rate,
            2,
            512,
            Box::new(MinstrelProcess::new_arrangement(
                player_muted,
                make_bank(true),
                Arc::new(MinstrelControls::default()),
            )),
        );
        let mut muted_out = Vec::with_capacity(rendered);
        for _ in 0..(rendered / 512) {
            offline_muted.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                muted_out.push(frame[0]);
            }
        }
        assert!(
            muted_out[..47_000].iter().all(|&s| s == 0.0),
            "muted Lane 1 must produce exact silence before Lane 2 enters at frame 48_000"
        );
        assert!(
            muted_out[48_500..rendered].iter().any(|&s| s.abs() > 0.1),
            "Lane 2 looped region must sound from beat 3 to bar end"
        );
    }

    #[test]
    fn sasplay_manifest_loads_and_renders_interactive_bundle() {
        let rate = 48_000u32;
        let encode_tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.3 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };

        let explore_drums = encode_tone(110.0, 96_000);
        let explore_pad = encode_tone(220.0, 96_000);
        let boss_lead = encode_tone(330.0, 96_000);
        let bridge_hit = encode_tone(440.0, 48_000);

        let manifest_json = format!(
            r#"{{
                "contractVersion": "0.1.0-draft",
                "title": "Sasplay Interactive Test",
                "initialTheme": "explore",
                "containerLayout": "loose-files",
                "themes": {{
                    "explore": {{
                        "bpm": 120.0,
                        "meter": {{ "numerator": 4, "denominator": 4 }},
                        "lengthTicks": {},
                        "postExitTailFrames": 4800,
                        "defaultSync": "bar",
                        "stems": [
                            {{ "id": "drums", "role": "drums", "uri": "explore/drums.qoa", "codec": "qoa" }},
                            {{ "id": "pad", "role": "pad", "uri": "explore/pad.qoa", "codec": "qoa" }}
                        ]
                    }},
                    "boss": {{
                        "bpm": 120.0,
                        "meter": {{ "numerator": 4, "denominator": 4 }},
                        "lengthTicks": {},
                        "postExitTailFrames": 4800,
                        "defaultSync": "bar",
                        "stems": [
                            {{ "id": "lead", "role": "lead", "uri": "boss/lead.qoa", "codec": "qoa" }}
                        ]
                    }}
                }},
                "transitions": [
                    {{
                        "from": "explore",
                        "to": "boss",
                        "kind": "bridge",
                        "bridgeUri": "bridges/to_boss.qoa",
                        "lengthTicks": {}
                    }}
                ]
            }}"#,
            4 * PPQ,
            4 * PPQ,
            2 * PPQ,
        );

        let controls = Arc::new(MinstrelControls::default());
        let bundle = MinstrelProcess::from_sasplay_manifest(
            &manifest_json,
            rate,
            42,
            Arc::clone(&controls),
            |uri| match uri {
                "explore/drums.qoa" => Ok(Arc::clone(&explore_drums)),
                "explore/pad.qoa" => Ok(Arc::clone(&explore_pad)),
                "boss/lead.qoa" => Ok(Arc::clone(&boss_lead)),
                "bridges/to_boss.qoa" => Ok(Arc::clone(&bridge_hit)),
                other => Err(PlayerError::Decode(format!("unknown asset {other}"))),
            },
        )
        .expect("valid .sasplay manifest");

        let boss_id = bundle.theme_ids["boss"];
        let mut offline = Offline::new(rate, 2, 512, Box::new(bundle.process));
        controls.request_theme(boss_id);

        let mut block = vec![0.0f32; 2 * 512];
        let mut max_peak = 0.0f32;
        for _ in 0..(3 * rate / 512) {
            offline.render(&mut block);
            for &s in &block {
                max_peak = max_peak.max(s.abs());
            }
        }
        assert!(
            max_peak > 0.1 && max_peak <= 0.72,
            "sasplay interactive bundle must render within safety limiter ceiling: {max_peak}"
        );
    }

    #[test]
    fn master_fx_biquad_and_delay_parity_and_safety_limiter() {
        use cantrips::biquad::BiquadMode;

        let rate = 48_000u32;
        let samples: Vec<f32> = (0..4_096)
            .map(|i| 0.8 * (i as f32 * 440.0 / rate as f32 * std::f32::consts::TAU).sin())
            .collect();
        let qoa_bytes = qoa::encode_qoa(&[&samples, &samples], rate).unwrap();
        let clip = Arc::new(AudioClip::decode_bytes(&qoa_bytes).unwrap());

        let fx = MasterFxConfig {
            biquad: Some(BiquadConfig {
                mode: BiquadMode::LowPass,
                freq_hz: 4_000.0,
                q: core::f64::consts::FRAC_1_SQRT_2,
            }),
            delay: Some(DelayConfig {
                delay_samples: 64,
                feedback: 0.35,
                damping: 0.25,
                mix: 0.3,
            }),
        };

        let mut web = WebRunner::new(
            Box::new(
                MinstrelProcess::new_linear(
                    Arc::clone(&clip),
                    true,
                    Arc::new(MinstrelControls::default()),
                )
                .with_master_fx(fx),
            ),
            rate,
            2,
            128,
        );
        let mut out_web = Vec::with_capacity(2_048);
        for _ in 0..16 {
            assert_eq!(web.render_quantum(128), 128);
            out_web.extend_from_slice(web.planar_out_channel(0, 128).unwrap());
        }

        let mut offline = Offline::new(
            rate,
            2,
            512,
            Box::new(
                MinstrelProcess::new_linear(clip, true, Arc::new(MinstrelControls::default()))
                    .with_master_fx(fx),
            ),
        );
        let mut out_off = Vec::with_capacity(2_048);
        let mut block = vec![0.0f32; 2 * 512];
        for _ in 0..4 {
            offline.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                out_off.push(frame[0]);
            }
        }

        assert_eq!(
            out_web, out_off,
            "master Biquad + StereoDelay FX must match across WebRunner (128) and Offline (512)"
        );
        let max_peak = out_off.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_peak > 0.2 && max_peak <= 0.72,
            "master FX output must stay within safety limiter ceiling: {max_peak}"
        );
    }
}
