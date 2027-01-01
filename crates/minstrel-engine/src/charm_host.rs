//! Host-side runtime charm supervisor with immutable dry-rail protection and
//! 4-stage graduated load-shedding.
//!
//! Guarantees that additive overlays and real-time charm DSP are always
//! sacrificed before base `.sasplay` audio playback can suffer a glitch,
//! dropout, or non-finite output sample.

use crate::presentation::{PresentationClock, SceneBeatSync, frames_to_ns};
use crate::song::ArtistPact;

/// Graduated 4-stage quality tier driven by the host supervisor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum CharmQualityTier {
    /// Stage 1: full steering, processing, and additive overlays.
    #[default]
    Full = 0,
    /// Stage 2: reduced internal charm DSP complexity.
    Reduced = 1,
    /// Stage 3: additive overlays faded out and skipped.
    ShedOverlays = 2,
    /// Stage 4: real-time charm DSP bypassed onto the untouched dry rail.
    BypassDsp = 3,
}

/// Reason a charm was downgraded by [`CharmHost`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharmShedReason {
    /// Rolling CPU usage exceeded budget.
    CpuBudget,
    /// A charm exceeded the hard block time deadline.
    MissedLookahead,
    /// Non-finite sample (`NaN` or `Inf`) was detected in charm output.
    NonFiniteOutput,
    /// OS thermal pressure requested lower CPU usage.
    Thermal,
    /// The device asked for more frames than the host was built for.
    OversizedBlock,
    /// The charm gave up in the middle of a block: a charm in a sandbox trapped or used up its fuel.
    Failed,
}

/// How hot the device says it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThermalPressure {
    /// No reason to save work.
    #[default]
    Nominal,
    /// The charm runs reduced.
    Serious,
    /// The charm stops; the song goes on alone.
    Critical,
}

/// Rational lookahead musical frame passed to charms on each block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharmLookaheadFrame {
    /// Sample rate in Hz.
    pub sample_rate_hz: u32,
    /// Playback position in ticks (`960` PPQ default).
    pub position_tick: u64,
    /// Tempo in milli-BPM.
    pub milli_bpm: u32,
    /// True when vocals occupy the current lookahead window.
    pub vocal_occupied: bool,
    /// What the listener hears as this block is made, in nanoseconds of audio
    /// ([`PresentationClock::presentation_time_ns`]).
    pub presentation_time_ns: u64,
    /// How long after that this block is heard.
    pub output_latency_ns: u64,
}

/// Runtime status snapshot exposed to transport badges and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharmStatusSnapshot {
    /// Active quality tier.
    pub quality_tier: CharmQualityTier,
    /// Last downgrade reason, if any.
    pub shed_reason: Option<CharmShedReason>,
    /// The charm broke a hard limit and stays off until it is switched off and on again.
    pub latched: bool,
    /// Smoothed CPU usage percentage (`0..=1000`).
    pub ewma_cpu_pct: u16,
    /// Number of blocks where shedding protected the base dry rail.
    pub protected_blocks: u64,
    /// Current dry/wet mix gain (`0..=1000` permille; `1000` = full wet).
    pub wet_mix_permille: u16,
}

/// User-facing transport badge state for runtime Rune Charms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum CharmBadge {
    /// Base `.sasplay` Original Mix is playing untouched (`CharmMode::None` or 50 ms bypass engaged).
    #[default]
    OriginalMix = 0,
    /// Active Rune Charm is processing within real-time budget.
    CharmActive = 1,
    /// Host shed overlays or bypassed charm DSP to protect Tier-0 `.sasplay` playback.
    CharmShed = 2,
}

impl CharmBadge {
    /// Stable numeric code exposed across WebAssembly and FFI boundaries.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Canonical transport badge string (`"ORIGINAL MIX"`, `"CHARM ACTIVE"`, or `"CHARM SHED"`).
    pub const fn label(self) -> &'static str {
        match self {
            Self::OriginalMix => "ORIGINAL MIX",
            Self::CharmActive => "CHARM ACTIVE",
            Self::CharmShed => "CHARM SHED",
        }
    }
}

/// Built-in prototype and SDK Rune Charm modes selectable from Web and CLI harnesses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum CharmMode {
    /// No charm selected; dry rail passes straight through.
    #[default]
    None = 0,
    /// Genre beat overlay aligned to the active tempo grid.
    Beatrify = 1,
    /// Ahead-of-time staged voice overlay with vocal-window ducking avoidance.
    VoiceOverlay = 2,
    /// Over-budget / NaN fault-injection charm proving Tier-0 dry-rail immunity.
    HostileStall = 3,
    /// Tempo-synced dotted-eighth dub echo charm hosted via `familiar-charm-abi`.
    PocketDub = 4,
    /// Spectral focus filter and calm traversal charm hosted via `familiar-charm-abi`.
    DeepWorkFocus = 5,
}

impl CharmMode {
    /// Parses a numeric Web/FFI mode code (`0..=5`, unknown codes map to [`CharmMode::None`]).
    pub const fn from_code(code: u32) -> Self {
        match code {
            1 => Self::Beatrify,
            2 => Self::VoiceOverlay,
            3 => Self::HostileStall,
            4 => Self::PocketDub,
            5 => Self::DeepWorkFocus,
            _ => Self::None,
        }
    }

    /// Parses a CLI mode flag (`"original-mix"`, `"beatrify"`, `"voice-overlay"`, `"hostile-stall"`, `"pocket-dub"`, `"deep-work-focus"`).
    pub fn parse_name(name: &str) -> Option<Self> {
        match name {
            "none" | "original-mix" => Some(Self::None),
            "beatrify" => Some(Self::Beatrify),
            "voice-overlay" => Some(Self::VoiceOverlay),
            "hostile-stall" => Some(Self::HostileStall),
            "pocket-dub" => Some(Self::PocketDub),
            "deep-work-focus" => Some(Self::DeepWorkFocus),
            _ => None,
        }
    }

    /// Canonical kebab-case mode identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "original-mix",
            Self::Beatrify => "beatrify",
            Self::VoiceOverlay => "voice-overlay",
            Self::HostileStall => "hostile-stall",
            Self::PocketDub => "pocket-dub",
            Self::DeepWorkFocus => "deep-work-focus",
        }
    }

    /// Whether the artist's pact lets this charm play with the song. [`CharmMode::None`] is always allowed.
    ///
    /// No charm here changes the harmony or chooses scenes, so `locked_harmony` and `allow_traversal_steering` refuse none.
    pub const fn allowed_by(self, pact: &ArtistPact) -> bool {
        match self {
            Self::None => true,
            Self::Beatrify | Self::VoiceOverlay => pact.allow_overlay_audio,
            Self::HostileStall | Self::PocketDub | Self::DeepWorkFocus => {
                pact.allow_master_processing
            }
        }
    }

    /// Static normalized (`0.0..=1.0`) macro dial specifications exposed for this charm mode (`0..=4` dials).
    pub const fn macros(self) -> &'static [CharmMacroSpec] {
        match self {
            Self::PocketDub => &POCKET_DUB_MACROS,
            Self::DeepWorkFocus => &DEEP_WORK_MACROS,
            Self::None | Self::Beatrify | Self::VoiceOverlay | Self::HostileStall => &[],
        }
    }
}

/// Metadata for one normalized (`0.0..=1.0`) user-facing macro dial on a [`CharmMode`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharmMacroSpec {
    /// Display label for the macro dial (for example `"Echo Send"`).
    pub name: &'static str,
    /// Default normalized position (`0.0..=1.0`) matching the charm's initial DSP state.
    pub default_normalized: f32,
}

const POCKET_DUB_MACROS: [CharmMacroSpec; 3] = [
    CharmMacroSpec {
        name: "Echo Send",
        default_normalized: 0.32 / 0.75,
    },
    CharmMacroSpec {
        name: "Feedback",
        default_normalized: 0.45 / 0.82,
    },
    CharmMacroSpec {
        name: "Tape Warmth",
        default_normalized: (0.65 - 0.05) / 0.87,
    },
];

const DEEP_WORK_MACROS: [CharmMacroSpec; 2] = [
    CharmMacroSpec {
        name: "Focus Filter",
        default_normalized: 0.55,
    },
    CharmMacroSpec {
        name: "Calm Target",
        default_normalized: 0.28,
    },
];

/// Bridges any `#![no_std]` [`familiar_charm_abi::RuneCharmProcessor`] into Minstrel's [`HostedCharm`] supervisor.
pub struct AbiCharmAdapter<C: familiar_charm_abi::RuneCharmProcessor>(pub C);

impl<C: familiar_charm_abi::RuneCharmProcessor> HostedCharm for AbiCharmAdapter<C> {
    fn set_quality(&mut self, tier: CharmQualityTier) {
        let abi_tier = match tier {
            CharmQualityTier::Full => familiar_charm_abi::QualityTier::Full,
            CharmQualityTier::Reduced => familiar_charm_abi::QualityTier::Reduced,
            CharmQualityTier::ShedOverlays => familiar_charm_abi::QualityTier::ShedOverlays,
            CharmQualityTier::BypassDsp => familiar_charm_abi::QualityTier::BypassDsp,
        };
        self.0.set_quality(abi_tier);
    }

    fn failed(&self) -> bool {
        self.0.failed()
    }

    fn process_block(
        &mut self,
        frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        let bar_ticks = 3_840u32;
        let rem_bar =
            (bar_ticks - ((frame.position_tick % u64::from(bar_ticks)) as u32)) % bar_ticks;
        let rem_beat = (960 - ((frame.position_tick % 960) as u32)) % 960;
        let horizon = familiar_charm_abi::HorizonClockFrame {
            lookahead: familiar_charm_abi::MusicalLookaheadFrame {
                sample_rate_hz: frame.sample_rate_hz,
                ticks_per_quarter: 960,
                position_tick: frame.position_tick,
                lookahead_ticks: bar_ticks,
                milli_bpm: frame.milli_bpm,
                meter_numerator: 4,
                meter_denominator: 4,
                key_root_pc: 0,
                key_is_minor: false,
                energy_permille: 500,
                vocal_occupied: frame.vocal_occupied,
            },
            downbeat_phase_ticks: rem_bar,
            ticks_until_cutoff: bar_ticks,
            vocal_free_window_ticks: if frame.vocal_occupied { 0 } else { bar_ticks },
            next_drum_transient_ticks: rem_beat,
            chord_interval_mask: 0b1001_0001,
            presentation_time_ns: frame.presentation_time_ns,
            output_latency_ns: frame.output_latency_ns,
        };
        let _ = self.0.process_horizon_block(
            &horizon,
            song_left,
            song_right,
            overlay_left,
            overlay_right,
        );
    }
}

/// Frames that a charm with a moving dial takes at once.
const DIAL_STEP_FRAMES: usize = 16;

/// A charm with `N` dials. A dial that is turned glides to its place, from one end to the other in 50 ms: a charm takes a
/// new value at once, and a jump of an echo's level is a click.
struct Dialled<C: familiar_charm_abi::RuneCharmProcessor, const N: usize> {
    charm: AbiCharmAdapter<C>,
    /// Where the listener put them.
    wanted: [f32; N],
    /// Where the charm has them.
    now: [f32; N],
    apply: fn(&mut C, [f32; N]),
}

impl<C: familiar_charm_abi::RuneCharmProcessor, const N: usize> Dialled<C, N> {
    fn new(charm: C, specs: &[CharmMacroSpec; N], apply: fn(&mut C, [f32; N])) -> Self {
        let places = specs.map(|spec| spec.default_normalized);
        Self {
            charm: AbiCharmAdapter(charm),
            wanted: places,
            now: places,
            apply,
        }
    }

    fn turn(&mut self, index: usize, value: f32) -> bool {
        let Some(dial) = self.wanted.get_mut(index) else {
            return false;
        };
        *dial = value;
        true
    }

    /// For a charm that nobody hears yet.
    fn arrive(&mut self) {
        self.now = self.wanted;
        (self.apply)(&mut self.charm.0, self.now);
    }
}

impl<C: familiar_charm_abi::RuneCharmProcessor, const N: usize> HostedCharm for Dialled<C, N> {
    fn set_quality(&mut self, tier: CharmQualityTier) {
        self.charm.set_quality(tier);
    }

    fn failed(&self) -> bool {
        self.charm.failed()
    }

    fn process_block(
        &mut self,
        frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        let (frames, mut at) = (song_left.len(), 0);
        let most = DIAL_STEP_FRAMES as f32 * 20.0 / frame.sample_rate_hz.max(1) as f32;
        while at < frames {
            let mut end = frames;
            if self.now != self.wanted {
                end = frames.min(at + DIAL_STEP_FRAMES);
                for (now, wanted) in self.now.iter_mut().zip(self.wanted) {
                    let way = wanted - *now;
                    *now = if way.abs() <= most {
                        wanted
                    } else {
                        *now + most.copysign(way)
                    };
                }
                (self.apply)(&mut self.charm.0, self.now);
            }
            let here = at..end;
            self.charm.process_block(
                frame,
                &mut song_left[here.clone()],
                &mut song_right[here.clone()],
                &mut overlay_left[here.clone()],
                &mut overlay_right[here],
            );
            at = end;
        }
    }
}

/// Zero-allocation runtime wrapper combining [`CharmHost`] and the prototype charms for Web and CLI hosts.
pub struct CharmRuntime {
    host: CharmHost,
    sample_rate_hz: u32,
    max_block_frames: usize,
    thermal: ThermalPressure,
    mode: CharmMode,
    /// The charm that was selected last, for its way out.
    last: CharmMode,
    pact: ArtistPact,
    original_mix_bypass: bool,
    milli_bpm: u32,
    position_tick: u64,
    tick_remainder: u64,
    block_counter: u64,
    presentation: PresentationClock,
    pending_scene_beat: Option<SceneBeatSync>,
    standing_still: bool,
    /// Frames processed since `presentation` was set.
    frames_since: u64,
    beatrify: BeatrifyCharm,
    voice: PreStagedVoiceOverlayCharm,
    hostile: HostileStallCharm,
    pocket_dub: Box<Dialled<familiar_charm_abi::charms::PocketDubCharm, 3>>,
    deep_work: Dialled<familiar_charm_abi::charms::DeepWorkFocusCharm, 2>,
    dry_left: Vec<f32>,
    dry_right: Vec<f32>,
    wet_left: Vec<f32>,
    wet_right: Vec<f32>,
}

impl CharmRuntime {
    /// Pre-allocates all scratch buffers for `max_block_frames` at `sample_rate_hz`.
    pub fn new(sample_rate_hz: u32, max_block_frames: usize) -> Self {
        let rate = sample_rate_hz.max(1);
        let max_block_frames = max_block_frames.max(1);
        let host = CharmHost::new_disabled(rate, max_block_frames);
        Self {
            host,
            sample_rate_hz: rate,
            max_block_frames,
            thermal: ThermalPressure::default(),
            mode: CharmMode::None,
            last: CharmMode::None,
            pact: ArtistPact::default(),
            original_mix_bypass: false,
            milli_bpm: 120_000,
            position_tick: 0,
            tick_remainder: 0,
            block_counter: 0,
            presentation: PresentationClock::default(),
            pending_scene_beat: None,
            standing_still: false,
            frames_since: 0,
            beatrify: BeatrifyCharm::new(),
            voice: PreStagedVoiceOverlayCharm::new(),
            hostile: HostileStallCharm::new(),
            pocket_dub: Box::new(Dialled::new(
                familiar_charm_abi::charms::PocketDubCharm::default(),
                &POCKET_DUB_MACROS,
                |charm, [send, feedback, warmth]| {
                    charm.set_macros(send * 0.75, feedback * 0.82, 0.05 + warmth * 0.87);
                },
            )),
            deep_work: Dialled::new(
                familiar_charm_abi::charms::DeepWorkFocusCharm::default(),
                &DEEP_WORK_MACROS,
                |charm, [focus_depth, calm_target]| {
                    charm.set_macros(focus_depth, (calm_target * 1000.0).round() as u16);
                },
            ),
            dry_left: vec![0.0; max_block_frames],
            dry_right: vec![0.0; max_block_frames],
            wet_left: vec![0.0; max_block_frames],
            wet_right: vec![0.0; max_block_frames],
        }
    }

    /// Takes over what the artist allows: [`crate::song::PlayableSong::pact`]. Call it for every song, before a charm is
    /// selected. A charm that is on and not allowed goes off. Until it is called, every charm is allowed.
    pub fn set_pact(&mut self, pact: &ArtistPact) {
        self.pact = pact.clone();
        self.set_mode(self.mode);
    }

    /// Whether the song's artist allows this charm ([`CharmMode::allowed_by`]).
    pub const fn allows(&self, mode: CharmMode) -> bool {
        mode.allowed_by(&self.pact)
    }

    /// Selects the active prototype charm mode. One that the artist does not allow is refused: the answer is `false`, and
    /// the song is heard as it is ([`CharmMode::None`]).
    pub fn set_mode(&mut self, mode: CharmMode) -> bool {
        let allowed = self.allows(mode);
        let mode = if allowed { mode } else { CharmMode::None };
        if mode != self.mode {
            self.block_counter = 0;
            self.host.reset_for_new_charm();
        }
        self.mode = mode;
        if mode != CharmMode::None {
            self.last = mode;
        }
        self.host
            .set_enabled(mode != CharmMode::None && !self.original_mix_bypass);
        allowed
    }

    /// Returns the currently selected charm mode.
    pub const fn mode(&self) -> CharmMode {
        self.mode
    }

    /// Returns the macro dial specifications for the currently selected charm mode (`0..=4` dials).
    pub const fn macro_specs(&self) -> &'static [CharmMacroSpec] {
        self.mode.macros()
    }

    /// Reads the current normalized (`0.0..=1.0`) value of macro dial `index` on the active charm mode,
    /// or `None` when `index` is out of range for the active mode.
    pub fn macro_param(&self, index: u8) -> Option<f32> {
        let idx = usize::from(index);
        match self.mode {
            CharmMode::PocketDub => self.pocket_dub.wanted.get(idx).copied(),
            CharmMode::DeepWorkFocus => self.deep_work.wanted.get(idx).copied(),
            CharmMode::None
            | CharmMode::Beatrify
            | CharmMode::VoiceOverlay
            | CharmMode::HostileStall => None,
        }
    }

    /// Updates macro dial `index` on the active charm mode with a normalized (`0.0..=1.0`) value without allocation.
    ///
    /// Non-finite inputs or out-of-range dial indices are ignored and return `false`.
    pub fn set_macro_param(&mut self, index: u8, normalized: f32) -> bool {
        self.set_mode_macro_param(self.mode, index, normalized)
    }

    /// Updates macro dial `index` on `mode` with a normalized (`0.0..=1.0`) value without allocation.
    ///
    /// Non-finite inputs or out-of-range dial indices are ignored and return `false`. While the charm is heard, the dial
    /// glides to its new place, so that turning it makes no click.
    pub fn set_mode_macro_param(&mut self, mode: CharmMode, index: u8, normalized: f32) -> bool {
        if !normalized.is_finite() {
            return false;
        }
        let clamped = normalized.clamp(0.0, 1.0);
        let idx = usize::from(index);
        let silent = mode != self.mode || self.block_counter == 0;
        match mode {
            CharmMode::PocketDub => {
                let known = self.pocket_dub.turn(idx, clamped);
                if silent {
                    self.pocket_dub.arrive();
                }
                known
            }
            CharmMode::DeepWorkFocus => {
                let known = self.deep_work.turn(idx, clamped);
                if silent {
                    self.deep_work.arrive();
                }
                known
            }
            CharmMode::None
            | CharmMode::Beatrify
            | CharmMode::VoiceOverlay
            | CharmMode::HostileStall => false,
        }
    }

    /// Resets all macro dials on the active charm mode to their default positions without allocation.
    pub fn reset_macro_params(&mut self) {
        let mode = self.mode;
        for (index, spec) in (0..).zip(mode.macros()) {
            self.set_mode_macro_param(mode, index, spec.default_normalized);
        }
    }

    /// Engages or releases the 50 ms clickless Original Mix bypass without losing the selected mode.
    pub fn set_original_mix_bypass(&mut self, bypass: bool) {
        self.original_mix_bypass = bypass;
        self.host
            .set_enabled(self.mode != CharmMode::None && !self.original_mix_bypass);
    }

    /// Returns true when Original Mix bypass is engaged or no charm is selected.
    pub const fn is_original_mix_bypass(&self) -> bool {
        matches!(self.mode, CharmMode::None) || self.original_mix_bypass
    }

    /// Returns true when the dry rail can pass straight through without invoking the ramp mixer.
    pub fn is_passthrough(&self) -> bool {
        self.is_original_mix_bypass() && self.host.status().wet_mix_permille == 0
    }

    /// Sets the active lookahead tempo in milli-BPM.
    pub fn set_milli_bpm(&mut self, milli_bpm: u32) {
        self.milli_bpm = milli_bpm.max(1_000);
    }

    /// Says what is heard at the callback whose audio is processed next ([`crate::MinstrelControls::presentation`]).
    /// Without it, charms get the time of the audio they process, and no latency.
    ///
    /// When the song also reports its active scene tempo and scene-local sample position, [`CharmRuntime`] locks its
    /// beat and bar phase directly to the active scene so beat- and phrase-synced charms never drift across scene
    /// transitions, crossfade joins, jumps, or mid-song activation.
    pub fn set_presentation(&mut self, clock: PresentationClock) {
        if let Some(sb) = clock.scene_beat
            && sb.milli_bpm > 0
        {
            self.milli_bpm = sb.milli_bpm.max(1_000);
        }
        self.pending_scene_beat = clock.scene_beat;
        self.presentation = clock;
        self.frames_since = 0;
    }

    fn sync_scene_beat(&mut self, total_frames: usize) {
        let Some(sb) = self.pending_scene_beat.take() else {
            return;
        };
        if sb.step <= 0.0 {
            self.standing_still = true;
            return;
        }
        self.standing_still = false;
        let start_song_frames = sb.end_scene_frame - (total_frames as f64) * sb.step;
        let per_tick = u64::from(self.sample_rate_hz) * 60_000;
        let per_bar = 3_840_i128 * i128::from(per_tick);
        let start_q16 = (start_song_frames * 65_536.0).round() as i128;
        let numer = start_q16 * 960 * i128::from(self.milli_bpm) * i128::from(self.sample_rate_hz);
        let denom = i128::from(crate::song::RATE) << 16;
        let sub_units = numer.div_euclid(denom);
        let wrapped = sub_units.rem_euclid(per_bar) as u128;
        self.position_tick = (wrapped / u128::from(per_tick)) as u64;
        self.tick_remainder = (wrapped % u128::from(per_tick)) as u64;
    }

    /// Says how hot the device is; the next block follows it.
    pub fn set_thermal_pressure(&mut self, thermal: ThermalPressure) {
        self.thermal = thermal;
    }

    /// Live status snapshot from the underlying [`CharmHost`].
    pub fn status(&self) -> CharmStatusSnapshot {
        self.host.status()
    }

    /// Current user-facing transport badge (`ORIGINAL MIX`, `CHARM ACTIVE`, or `CHARM SHED`).
    pub fn badge(&self) -> CharmBadge {
        if self.is_original_mix_bypass() {
            CharmBadge::OriginalMix
        } else if self.host.status().quality_tier >= CharmQualityTier::ShedOverlays {
            CharmBadge::CharmShed
        } else {
            CharmBadge::CharmActive
        }
    }

    /// Processes planar stereo slices around the immutable Tier-0 dry rail without heap allocation.
    pub fn process_planar(
        &mut self,
        dry_left: &[f32],
        dry_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) {
        let frames = dry_left
            .len()
            .min(dry_right.len())
            .min(out_left.len())
            .min(out_right.len())
            .min(self.max_block_frames);
        self.sync_scene_beat(frames);
        if self.is_passthrough() {
            out_left[..frames].copy_from_slice(&dry_left[..frames]);
            out_right[..frames].copy_from_slice(&dry_right[..frames]);
            self.advance_clock(frames);
            return;
        }
        let lookahead = self.lookahead();
        let block_idx = self.block_counter;
        // A charm that was switched off is the one that fades out.
        let heard = match self.mode {
            CharmMode::None => self.last,
            mode => mode,
        };
        match heard {
            CharmMode::None | CharmMode::Beatrify => {
                self.beatrify
                    .set_sub_tick(self.tick_remainder, self.standing_still);
                self.host.process_block(
                    &mut self.beatrify,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    15.0,
                    self.thermal,
                );
            }
            CharmMode::VoiceOverlay => {
                self.voice
                    .set_sub_tick(self.tick_remainder, self.standing_still);
                self.host.process_block(
                    &mut self.voice,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    18.0,
                    self.thermal,
                );
            }
            CharmMode::HostileStall => {
                // Inject deterministic NaN on block 2 and >100% block budget from block 4 to prove Tier-0 shedding.
                self.hostile.inject_nan = block_idx == 2 || block_idx % 64 == 8;
                let cpu_pct = if block_idx >= 4 { 1_000.0 } else { 20.0 };
                self.host.process_block(
                    &mut self.hostile,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    cpu_pct,
                    self.thermal,
                );
            }
            CharmMode::PocketDub => {
                self.host.process_block(
                    &mut *self.pocket_dub,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    14.0,
                    self.thermal,
                );
            }
            CharmMode::DeepWorkFocus => {
                self.host.process_block(
                    &mut self.deep_work,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    10.0,
                    self.thermal,
                );
            }
        }
        self.advance_clock(frames);
    }

    /// Processes an interleaved stereo `[L, R, L, R, ...]` buffer in place without heap allocation.
    ///
    /// A buffer longer than the runtime was made for is processed in several blocks.
    pub fn process_interleaved_in_place(&mut self, interleaved: &mut [f32]) {
        self.sync_scene_beat(interleaved.len() / 2);
        // The scratch leaves `self` for the call and comes back: nothing is allocated.
        let mut dry_left = core::mem::take(&mut self.dry_left);
        let mut dry_right = core::mem::take(&mut self.dry_right);
        let mut wet_left = core::mem::take(&mut self.wet_left);
        let mut wet_right = core::mem::take(&mut self.wet_right);
        for block in interleaved.chunks_mut(self.max_block_frames * 2) {
            let frames = block.len() / 2;
            if self.is_passthrough() {
                self.advance_clock(frames);
                continue;
            }
            for (i, pair) in block.as_chunks::<2>().0.iter().enumerate() {
                dry_left[i] = pair[0];
                dry_right[i] = pair[1];
            }
            self.process_planar(
                &dry_left[..frames],
                &dry_right[..frames],
                &mut wet_left[..frames],
                &mut wet_right[..frames],
            );
            for (i, pair) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                pair[0] = wet_left[i];
                pair[1] = wet_right[i];
            }
        }
        self.dry_left = dry_left;
        self.dry_right = dry_right;
        self.wet_left = wet_left;
        self.wet_right = wet_right;
    }

    /// What the next block's charm is told.
    fn lookahead(&self) -> CharmLookaheadFrame {
        CharmLookaheadFrame {
            sample_rate_hz: self.sample_rate_hz,
            position_tick: self.position_tick,
            milli_bpm: self.milli_bpm,
            vocal_occupied: false,
            presentation_time_ns: self.presentation.presentation_time_ns
                + frames_to_ns(self.frames_since, self.sample_rate_hz),
            output_latency_ns: self.presentation.output_latency_ns,
        }
    }

    fn advance_clock(&mut self, frames: usize) {
        if !self.standing_still {
            // What is left over after whole ticks waits for the next block, or the beat would run slow.
            let per_tick = u64::from(self.sample_rate_hz) * 60_000;
            let due = self.tick_remainder + frames as u64 * 960 * u64::from(self.milli_bpm);
            self.position_tick = self.position_tick.saturating_add(due / per_tick);
            self.tick_remainder = due % per_tick;
        }
        self.frames_since += frames as u64;
        self.block_counter = self.block_counter.saturating_add(1);
    }
}

/// Minimal zero-allocation charm processor hosted by [`CharmHost`].
pub trait HostedCharm {
    /// Updates charm complexity when the host changes quality tiers.
    fn set_quality(&mut self, tier: CharmQualityTier);

    /// Whether the charm gave up in the middle of the last block. The host then stops it, and fades out what was heard.
    fn failed(&self) -> bool {
        false
    }

    /// Processes song audio and optional additive overlays in place.
    fn process_block(
        &mut self,
        frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    );
}

/// Supervises a hosted charm around an immutable dry rail with a 50 ms
/// toggle ramp, 4-stage load-shedding, 10 s anti-flutter cooldown,
/// and `-0.3 dBTP` ceiling guard.
///
/// The ramp is linear: a charm's output is mostly the song itself, and an
/// equal-power fade between two copies of one signal is 3 dB too loud halfway.
///
/// A charm that is switched off or loses its overlays keeps running until its
/// ramp ends. One that must stop at once (overrun, non-finite output) has no
/// more output to fade, so the distance it left between output and song is
/// faded instead.
///
/// The host cannot interrupt a charm: a call that stalls makes its own callback
/// late. The host only sees to it that the next callbacks are on time.
///
/// A charm that was shed early, for load or heat, comes back by itself after the
/// cooldown. So does one that missed a deadline: a busy phone can take the
/// processor away once without the charm being at fault. A third miss without a
/// clean minute after the one before, a non-finite sample, a charm that gave up in
/// the middle of a block, or a block longer than promised stops the charm until
/// [`CharmHost::set_enabled`] switches it off and on.
pub struct CharmHost {
    ramp_samples: usize,
    cooldown_samples: usize,
    misses_samples: usize,
    wet_mix: f32,
    overlay_mix: f32,
    enabled: bool,
    tier: CharmQualityTier,
    shed_reason: Option<CharmShedReason>,
    ewma_cpu_pct: f32,
    cooldown_remaining: usize,
    protected_blocks: u64,
    latched: bool,
    /// Missed deadlines that count, and the frames left until they are forgotten.
    misses: u8,
    misses_remaining: usize,
    /// The charm has not been told yet that its overlays are shed: they still fade.
    shed_pending: bool,
    /// Last output and last dry sample of each side.
    last_out: [f32; 2],
    last_dry: [f32; 2],
    /// Distance between output and song when a charm was stopped, and how long it still fades.
    residual: [f32; 2],
    residual_remaining: usize,
    /// Pre-allocated scratch buffers so the audio callback never allocates.
    wet_left: Vec<f32>,
    wet_right: Vec<f32>,
    overlay_left: Vec<f32>,
    overlay_right: Vec<f32>,
}

/// The missed deadline that stops a charm for good, and the clean time after which earlier ones are forgotten.
const MISSES_TO_STOP: u8 = 3;
const MISSES_FORGOTTEN_SECONDS: usize = 60;

const CEILING_LINEAR: f32 = 0.966_050_86; // -0.3 dBTP

impl CharmHost {
    /// Builds a new host with pre-allocated scratch buffers for `max_block_frames`.
    pub fn new(sample_rate_hz: u32, max_block_frames: usize) -> Self {
        let ramp_samples = ((sample_rate_hz as u64 * 50) / 1000).max(1) as usize;
        let cooldown_samples = (sample_rate_hz as u64 * 10) as usize;
        Self {
            ramp_samples,
            cooldown_samples,
            misses_samples: sample_rate_hz as usize * MISSES_FORGOTTEN_SECONDS,
            wet_mix: 1.0,
            overlay_mix: 1.0,
            enabled: true,
            tier: CharmQualityTier::Full,
            shed_reason: None,
            ewma_cpu_pct: 0.0,
            cooldown_remaining: 0,
            protected_blocks: 0,
            latched: false,
            misses: 0,
            misses_remaining: 0,
            shed_pending: false,
            last_out: [0.0; 2],
            last_dry: [0.0; 2],
            residual: [0.0; 2],
            residual_remaining: 0,
            wet_left: vec![0.0; max_block_frames],
            wet_right: vec![0.0; max_block_frames],
            overlay_left: vec![0.0; max_block_frames],
            overlay_right: vec![0.0; max_block_frames],
        }
    }

    /// Builds a new host starting in disabled Original Mix passthrough (`wet_mix = 0.0`),
    /// ramping smoothly up over 50 ms when [`CharmHost::set_enabled`] is turned on.
    pub fn new_disabled(sample_rate_hz: u32, max_block_frames: usize) -> Self {
        let mut host = Self::new(sample_rate_hz, max_block_frames);
        host.enabled = false;
        host.wet_mix = 0.0;
        host.overlay_mix = 0.0;
        host
    }

    /// Toggles the charm on or off; output ramps smoothly over 50 ms.
    ///
    /// Going from off to on also gives a charm that was stopped for a fault a new chance.
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled && !self.enabled && self.latched {
            self.latched = false;
            self.misses = 0;
            self.cooldown_remaining = 0;
            self.ewma_cpu_pct = 0.0;
        }
        self.enabled = enabled;
    }

    /// Clears any fault or cooldown from an earlier charm when switching to a different charm,
    /// while preserving smooth wet/dry ramp continuity.
    pub fn reset_for_new_charm(&mut self) {
        self.latched = false;
        self.misses = 0;
        self.misses_remaining = 0;
        self.cooldown_remaining = 0;
        self.ewma_cpu_pct = 0.0;
        self.tier = CharmQualityTier::Full;
        self.shed_reason = None;
        self.shed_pending = false;
    }

    /// Returns a copy of the host's live health snapshot.
    pub fn status(&self) -> CharmStatusSnapshot {
        CharmStatusSnapshot {
            quality_tier: self.tier,
            shed_reason: self.shed_reason,
            latched: self.latched,
            ewma_cpu_pct: self.ewma_cpu_pct.clamp(0.0, 1000.0) as u16,
            protected_blocks: self.protected_blocks,
            wet_mix_permille: (self.wet_mix.clamp(0.0, 1.0) * 1000.0) as u16,
        }
    }

    /// Processes one block around the immutable `dry_left`/`dry_right` rail.
    ///
    /// `measured_cpu_pct` is the caller's reported charm execution time as a
    /// percentage of the block duration (`100.0` = 100% of callback budget,
    /// `1000.0` = 10x overrun).
    #[allow(clippy::too_many_arguments)]
    pub fn process_block<C: HostedCharm>(
        &mut self,
        charm: &mut C,
        frame: &CharmLookaheadFrame,
        dry_left: &[f32],
        dry_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
        measured_cpu_pct: f32,
        thermal: ThermalPressure,
    ) {
        let frames = dry_left
            .len()
            .min(dry_right.len())
            .min(out_left.len())
            .min(out_right.len());
        if frames == 0 {
            return;
        }

        // Smooth EWMA CPU estimate.
        let clamped_cpu = if measured_cpu_pct.is_finite() {
            measured_cpu_pct.max(0.0)
        } else {
            1000.0
        };
        self.ewma_cpu_pct = 0.85 * self.ewma_cpu_pct + 0.15 * clamped_cpu;

        let mut desired_tier = self.update_tier(charm, clamped_cpu, thermal, frames);
        if frames > self.wet_left.len() && !self.latched {
            self.latch(charm, CharmShedReason::OversizedBlock);
            desired_tier = self.tier;
        }
        let audible = self.wet_mix > 0.0 || self.overlay_mix > 0.0;
        let run_charm = desired_tier != CharmQualityTier::BypassDsp && (self.enabled || audible);

        let mut fault = false;
        if run_charm {
            self.wet_left[..frames].copy_from_slice(&dry_left[..frames]);
            self.wet_right[..frames].copy_from_slice(&dry_right[..frames]);
            self.overlay_left[..frames].fill(0.0);
            self.overlay_right[..frames].fill(0.0);

            charm.process_block(
                frame,
                &mut self.wet_left[..frames],
                &mut self.wet_right[..frames],
                &mut self.overlay_left[..frames],
                &mut self.overlay_right[..frames],
            );

            // Scrub non-finite output before it can ever touch the mixer.
            let non_finite = [
                &self.wet_left,
                &self.wet_right,
                &self.overlay_left,
                &self.overlay_right,
            ]
            .iter()
            .any(|side| side[..frames].iter().any(|sample| !sample.is_finite()));
            fault = non_finite || charm.failed();
            if fault {
                self.latch(
                    charm,
                    if non_finite {
                        CharmShedReason::NonFiniteOutput
                    } else {
                        CharmShedReason::Failed
                    },
                );
            }
        }

        let charm_heard = run_charm && !fault;
        if !charm_heard && audible {
            for side in 0..2 {
                self.residual[side] = self.last_out[side] - self.last_dry[side];
            }
            self.residual_remaining = self.ramp_samples;
            self.wet_mix = 0.0;
            self.overlay_mix = 0.0;
        }

        let target_wet = if self.enabled && charm_heard {
            1.0
        } else {
            0.0
        };
        let target_overlay = if self.tier <= CharmQualityTier::Reduced {
            target_wet
        } else {
            0.0
        };

        if self.tier >= CharmQualityTier::ShedOverlays {
            self.protected_blocks = self.protected_blocks.saturating_add(1);
        }

        let (dry_left, dry_right) = (&dry_left[..frames], &dry_right[..frames]);
        let (out_left, out_right) = (&mut out_left[..frames], &mut out_right[..frames]);
        if !charm_heard && self.residual_remaining == 0 {
            for i in 0..frames {
                out_left[i] = finite(dry_left[i]).clamp(-CEILING_LINEAR, CEILING_LINEAR);
                out_right[i] = finite(dry_right[i]).clamp(-CEILING_LINEAR, CEILING_LINEAR);
            }
        } else if charm_heard
            && self.residual_remaining == 0
            && self.wet_mix == target_wet
            && self.overlay_mix == target_overlay
        {
            let (wet_g, ov_g) = (self.wet_mix, self.overlay_mix);
            let dry_g = 1.0 - wet_g;
            for i in 0..frames {
                let left = finite(dry_left[i]) * dry_g
                    + self.wet_left[i] * wet_g
                    + self.overlay_left[i] * ov_g;
                let right = finite(dry_right[i]) * dry_g
                    + self.wet_right[i] * wet_g
                    + self.overlay_right[i] * ov_g;
                out_left[i] = left.clamp(-CEILING_LINEAR, CEILING_LINEAR);
                out_right[i] = right.clamp(-CEILING_LINEAR, CEILING_LINEAR);
            }
        } else {
            let step = 1.0 / (self.ramp_samples as f32);
            for i in 0..frames {
                self.wet_mix = approach(self.wet_mix, target_wet, step);
                self.overlay_mix = approach(self.overlay_mix, target_overlay, step);
                self.residual_remaining = self.residual_remaining.saturating_sub(1);
                let left_over = self.residual_remaining as f32 * step;

                let (d_l, d_r) = (finite(dry_left[i]), finite(dry_right[i]));
                let (mut left, mut right) = (d_l, d_r);
                if charm_heard {
                    let dry_g = 1.0 - self.wet_mix;
                    left = d_l * dry_g
                        + self.wet_left[i] * self.wet_mix
                        + self.overlay_left[i] * self.overlay_mix;
                    right = d_r * dry_g
                        + self.wet_right[i] * self.wet_mix
                        + self.overlay_right[i] * self.overlay_mix;
                }
                left += self.residual[0] * left_over;
                right += self.residual[1] * left_over;
                out_left[i] = left.clamp(-CEILING_LINEAR, CEILING_LINEAR);
                out_right[i] = right.clamp(-CEILING_LINEAR, CEILING_LINEAR);
            }
        }

        let last = frames - 1;
        self.last_out = [out_left[last], out_right[last]];
        self.last_dry = [finite(dry_left[last]), finite(dry_right[last])];
        if self.shed_pending && self.overlay_mix == 0.0 {
            self.shed_pending = false;
            charm.set_quality(CharmQualityTier::ShedOverlays);
        }
    }

    /// Stops a charm that broke a hard limit.
    fn latch<C: HostedCharm>(&mut self, charm: &mut C, reason: CharmShedReason) {
        self.latched = true;
        self.force_tier(charm, CharmQualityTier::BypassDsp, reason);
    }

    fn force_tier<C: HostedCharm>(
        &mut self,
        charm: &mut C,
        next: CharmQualityTier,
        reason: CharmShedReason,
    ) {
        self.tier = next;
        self.shed_reason = Some(reason);
        self.cooldown_remaining = self.cooldown_samples;
        self.shed_pending = next == CharmQualityTier::ShedOverlays && self.overlay_mix > 0.0;
        if !self.shed_pending {
            charm.set_quality(next);
        }
    }

    fn update_tier<C: HostedCharm>(
        &mut self,
        charm: &mut C,
        block_cpu_pct: f32,
        thermal: ThermalPressure,
        frames: usize,
    ) -> CharmQualityTier {
        if self.cooldown_remaining > 0 {
            self.cooldown_remaining = self.cooldown_remaining.saturating_sub(frames);
        }

        self.misses_remaining = self.misses_remaining.saturating_sub(frames);
        if self.misses_remaining == 0 {
            self.misses = 0;
        }

        if self.latched {
            return self.tier;
        }

        // Immediate emergency bypass on severe single-block overrun. A charm that is already bypassed did not cause it.
        if block_cpu_pct > 100.0 && self.tier != CharmQualityTier::BypassDsp {
            self.misses += 1;
            self.misses_remaining = self.misses_samples;
            if self.misses >= MISSES_TO_STOP {
                self.latch(charm, CharmShedReason::MissedLookahead);
            } else {
                self.force_tier(
                    charm,
                    CharmQualityTier::BypassDsp,
                    CharmShedReason::MissedLookahead,
                );
            }
            return self.tier;
        }

        if thermal == ThermalPressure::Critical {
            self.force_tier(charm, CharmQualityTier::BypassDsp, CharmShedReason::Thermal);
        } else if self.ewma_cpu_pct > 70.0 {
            self.force_tier(
                charm,
                CharmQualityTier::BypassDsp,
                CharmShedReason::CpuBudget,
            );
        } else if self.ewma_cpu_pct > 60.0 && self.tier < CharmQualityTier::ShedOverlays {
            self.force_tier(
                charm,
                CharmQualityTier::ShedOverlays,
                CharmShedReason::CpuBudget,
            );
        } else if (self.ewma_cpu_pct > 45.0 || thermal == ThermalPressure::Serious)
            && self.tier < CharmQualityTier::Reduced
        {
            self.force_tier(
                charm,
                CharmQualityTier::Reduced,
                if thermal == ThermalPressure::Serious {
                    CharmShedReason::Thermal
                } else {
                    CharmShedReason::CpuBudget
                },
            );
        } else if self.cooldown_remaining == 0
            && self.ewma_cpu_pct < 30.0
            && thermal == ThermalPressure::Nominal
            && self.tier != CharmQualityTier::Full
        {
            self.tier = CharmQualityTier::Full;
            self.shed_reason = None;
            charm.set_quality(CharmQualityTier::Full);
        }

        self.tier
    }
}

#[inline]
fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[inline]
fn approach(current: f32, target: f32, step: f32) -> f32 {
    if current < target {
        (current + step).min(target)
    } else if current > target {
        (current - step).max(target)
    } else {
        target
    }
}

/// Fixture 1: additive beat overlay locked to the active scene's rational beat grid.
pub struct BeatrifyCharm {
    sub_tick_remainder: u64,
    standing_still: bool,
    tier: CharmQualityTier,
}

impl Default for BeatrifyCharm {
    fn default() -> Self {
        Self::new()
    }
}

impl BeatrifyCharm {
    /// Creates a new beat-overlay fixture.
    pub const fn new() -> Self {
        Self {
            sub_tick_remainder: 0,
            standing_still: false,
            tier: CharmQualityTier::Full,
        }
    }

    pub(crate) fn set_sub_tick(&mut self, sub_tick_remainder: u64, standing_still: bool) {
        self.sub_tick_remainder = sub_tick_remainder;
        self.standing_still = standing_still;
    }
}

impl HostedCharm for BeatrifyCharm {
    fn set_quality(&mut self, tier: CharmQualityTier) {
        self.tier = tier;
    }

    fn process_block(
        &mut self,
        frame: &CharmLookaheadFrame,
        _song_left: &mut [f32],
        _song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        if self.tier >= CharmQualityTier::ShedOverlays || self.standing_still {
            return;
        }
        let per_tick = u64::from(frame.sample_rate_hz.max(1)) * 60_000;
        let per_beat = 960 * per_tick;
        let step = 960 * u64::from(frame.milli_bpm.max(1));
        let base_sub =
            (frame.position_tick % 960) * per_tick + (self.sub_tick_remainder % per_tick);
        let amp = if self.tier == CharmQualityTier::Reduced {
            0.12
        } else {
            0.2
        };
        for i in 0..overlay_left.len() {
            let beat_sub = (base_sub + (i as u64).saturating_mul(step)) % per_beat;
            let pos = beat_sub / step;
            let click = if pos < 256 {
                amp * (1.0 - pos as f32 / 256.0)
            } else {
                0.0
            };
            overlay_left[i] = click;
            overlay_right[i] = click;
        }
    }
}

/// Fixture 2: pre-staged spoken/voice overlay locked to the active bar/beat grid that ducks song midrange when vocals are absent.
pub struct PreStagedVoiceOverlayCharm {
    sub_tick_remainder: u64,
    standing_still: bool,
    tier: CharmQualityTier,
}

impl Default for PreStagedVoiceOverlayCharm {
    fn default() -> Self {
        Self::new()
    }
}

impl PreStagedVoiceOverlayCharm {
    /// Creates a new voice-overlay fixture.
    pub const fn new() -> Self {
        Self {
            sub_tick_remainder: 0,
            standing_still: false,
            tier: CharmQualityTier::Full,
        }
    }

    pub(crate) fn set_sub_tick(&mut self, sub_tick_remainder: u64, standing_still: bool) {
        self.sub_tick_remainder = sub_tick_remainder;
        self.standing_still = standing_still;
    }
}

impl HostedCharm for PreStagedVoiceOverlayCharm {
    fn set_quality(&mut self, tier: CharmQualityTier) {
        self.tier = tier;
    }

    fn process_block(
        &mut self,
        frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        if frame.vocal_occupied || self.standing_still {
            // Leave song untouched when vocals already occupy the window or playback stands still.
            return;
        }
        let per_tick = u64::from(frame.sample_rate_hz.max(1)) * 60_000;
        let per_beat = 960 * per_tick;
        let per_bar = 3_840 * per_tick;
        let step = 960 * u64::from(frame.milli_bpm.max(1));
        let base_bar_sub =
            (frame.position_tick % 3_840) * per_tick + (self.sub_tick_remainder % per_tick);
        let frames = song_left.len().min(song_right.len());
        for i in 0..frames {
            song_left[i] *= 0.67;
            song_right[i] *= 0.67;
            if self.tier < CharmQualityTier::ShedOverlays {
                let bar_sub = (base_bar_sub + (i as u64).saturating_mul(step)) % per_bar;
                let beat_sub = bar_sub % per_beat;
                let carrier_angle =
                    core::f64::consts::TAU * 110.0 * (beat_sub as f64 / per_beat as f64);
                let phrase_env =
                    0.35 + 0.65 * (core::f64::consts::PI * (bar_sub as f64 / per_bar as f64)).sin();
                let tone = (0.08 * phrase_env * carrier_angle.sin()) as f32;
                overlay_left[i] = tone;
                overlay_right[i] = tone;
            }
        }
    }
}

/// Fixture 3: hostile charm that emits NaN or requests heavy load to verify Tier-0 isolation.
pub struct HostileStallCharm {
    /// When true, injects `NaN` samples into the wet/overlay buffers.
    pub inject_nan: bool,
}

impl Default for HostileStallCharm {
    fn default() -> Self {
        Self::new()
    }
}

impl HostileStallCharm {
    /// Creates a hostile stall test fixture.
    pub const fn new() -> Self {
        Self { inject_nan: false }
    }
}

impl HostedCharm for HostileStallCharm {
    fn set_quality(&mut self, _tier: CharmQualityTier) {}

    fn process_block(
        &mut self,
        _frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        if self.inject_nan {
            if let Some(s) = song_left.first_mut() {
                *s = f32::NAN;
            }
            if let Some(s) = song_right.first_mut() {
                *s = f32::INFINITY;
            }
            if let Some(s) = overlay_left.first_mut() {
                *s = f32::NEG_INFINITY;
            }
            if let Some(s) = overlay_right.first_mut() {
                *s = f32::NAN;
            }
        } else {
            for i in 0..song_left.len() {
                song_left[i] *= 2.5;
                song_right[i] *= 2.5;
                overlay_left[i] = 0.5;
                overlay_right[i] = 0.5;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame(vocal_occupied: bool) -> CharmLookaheadFrame {
        CharmLookaheadFrame {
            sample_rate_hz: 48_000,
            position_tick: 0,
            milli_bpm: 120_000,
            vocal_occupied,
            presentation_time_ns: 0,
            output_latency_ns: 0,
        }
    }

    #[test]
    fn four_stage_shedding_and_cooldown_hysteresis_protect_dry_rail() {
        let mut host = CharmHost::new(48_000, 128);
        let mut charm = BeatrifyCharm::new();
        let dry_l = vec![0.25_f32; 128];
        let dry_r = vec![-0.25_f32; 128];
        let mut out_l = vec![0.0_f32; 128];
        let mut out_r = vec![0.0_f32; 128];

        host.process_block(
            &mut charm,
            &sample_frame(false),
            &dry_l,
            &dry_r,
            &mut out_l,
            &mut out_r,
            15.0,
            ThermalPressure::Nominal,
        );
        assert_eq!(host.status().quality_tier, CharmQualityTier::Full);

        // Sustained 55% pushes into Reduced.
        for _ in 0..30 {
            host.process_block(
                &mut charm,
                &sample_frame(false),
                &dry_l,
                &dry_r,
                &mut out_l,
                &mut out_r,
                55.0,
                ThermalPressure::Nominal,
            );
        }
        assert_eq!(host.status().quality_tier, CharmQualityTier::Reduced);

        // Sustained 66% pushes into ShedOverlays.
        for _ in 0..30 {
            host.process_block(
                &mut charm,
                &sample_frame(false),
                &dry_l,
                &dry_r,
                &mut out_l,
                &mut out_r,
                66.0,
                ThermalPressure::Nominal,
            );
        }
        assert_eq!(host.status().quality_tier, CharmQualityTier::ShedOverlays);

        // Dropping CPU briefly during 10 s cooldown must NOT flutter back to Full.
        host.process_block(
            &mut charm,
            &sample_frame(false),
            &dry_l,
            &dry_r,
            &mut out_l,
            &mut out_r,
            10.0,
            ThermalPressure::Nominal,
        );
        assert_eq!(host.status().quality_tier, CharmQualityTier::ShedOverlays);

        // After 10 seconds at low load (< 30%), recovers cleanly to Full.
        for _ in 0..3800 {
            host.process_block(
                &mut charm,
                &sample_frame(false),
                &dry_l,
                &dry_r,
                &mut out_l,
                &mut out_r,
                10.0,
                ThermalPressure::Nominal,
            );
        }
        assert_eq!(host.status().quality_tier, CharmQualityTier::Full);
    }

    #[test]
    fn hostile_stall_and_nan_over_ten_thousand_callbacks_produce_zero_glitches() {
        let mut host = CharmHost::new(48_000, 128);
        let mut charm = HostileStallCharm::new();
        let dry_l: Vec<f32> = (0..128).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
        let dry_r: Vec<f32> = (0..128).map(|i| 0.3 * (i as f32 * 0.05).cos()).collect();
        let mut out_l = vec![0.0_f32; 128];
        let mut out_r = vec![0.0_f32; 128];

        for block in 0..10_500 {
            // Once while the charm still runs, and later while it is stopped.
            charm.inject_nan = block % 500 == 5;
            let cpu = if block >= 10 { 1000.0 } else { 15.0 };
            host.process_block(
                &mut charm,
                &sample_frame(false),
                &dry_l,
                &dry_r,
                &mut out_l,
                &mut out_r,
                cpu,
                ThermalPressure::Nominal,
            );
            for i in 0..128 {
                assert!(out_l[i].is_finite());
                assert!(out_r[i].is_finite());
                assert!(out_l[i].abs() <= CEILING_LINEAR);
                assert!(out_r[i].abs() <= CEILING_LINEAR);
            }
        }
        assert_eq!(host.status().quality_tier, CharmQualityTier::BypassDsp);
        assert!(host.status().protected_blocks > 10_000);
        // Once wet_mix finishes ramping to 0, output matches the untouched dry rail bit-for-bit.
        assert_eq!(out_l, dry_l);
        assert_eq!(out_r, dry_r);
    }

    #[test]
    fn voice_overlay_ducks_only_when_vocals_are_absent_and_toggles_smoothly() {
        let mut host = CharmHost::new(48_000, 128);
        let mut charm = PreStagedVoiceOverlayCharm::new();
        let dry_l = vec![0.3_f32; 128];
        let dry_r = vec![0.3_f32; 128];
        let mut out_l = vec![0.0_f32; 128];
        let mut out_r = vec![0.0_f32; 128];

        host.process_block(
            &mut charm,
            &sample_frame(true),
            &dry_l,
            &dry_r,
            &mut out_l,
            &mut out_r,
            10.0,
            ThermalPressure::Nominal,
        );
        assert!((out_l[0] - 0.3).abs() < 1e-4);

        host.process_block(
            &mut charm,
            &sample_frame(false),
            &dry_l,
            &dry_r,
            &mut out_l,
            &mut out_r,
            10.0,
            ThermalPressure::Nominal,
        );
        assert!(out_l[0] < 0.25);

        host.set_enabled(false);
        let mut prev = host.status().wet_mix_permille;
        for _ in 0..25 {
            host.process_block(
                &mut charm,
                &sample_frame(false),
                &dry_l,
                &dry_r,
                &mut out_l,
                &mut out_r,
                10.0,
                ThermalPressure::Nominal,
            );
            let now = host.status().wet_mix_permille;
            assert!(now <= prev);
            prev = now;
        }
        assert_eq!(host.status().wet_mix_permille, 0);
    }

    #[test]
    fn a_long_interleaved_block_gets_the_charm_from_its_first_frame_to_its_last() {
        // Devices ask for 512 or 1,024 frames at once; what is heard may not depend on that.
        let wet = |frames: usize| {
            let mut runtime = CharmRuntime::new(48_000, frames);
            runtime.set_mode(CharmMode::Beatrify);
            let mut sound = vec![0.25f32; 96_000];
            for block in sound.chunks_mut(frames * 2) {
                runtime.process_interleaved_in_place(block);
            }
            sound
        };
        let long = wet(1_024);
        assert!(
            long == wet(1_024 / 8),
            "the same sound in long and in short blocks"
        );
        assert!(
            long.iter().all(|sample| (0.2..0.6).contains(sample)),
            "the song is under it"
        );
        assert!(
            long[48_000..].iter().any(|sample| *sample > 0.4),
            "the beat is on it"
        );
    }

    #[test]
    fn the_beat_clock_keeps_the_part_of_a_tick_that_a_block_leaves_over() {
        let mut runtime = CharmRuntime::new(48_000, 128);
        // A minute at 120 beats a minute, 960 ticks a beat.
        for _ in 0..48_000 * 60 / 128 {
            runtime.process_interleaved_in_place(&mut [0.0; 256]);
        }
        assert_eq!(runtime.position_tick, 120 * 960);
    }

    #[test]
    fn heat_stops_the_charm_and_leaves_the_song() {
        let mut runtime = CharmRuntime::new(48_000, 512);
        runtime.set_mode(CharmMode::Beatrify);
        let second = |runtime: &mut CharmRuntime| {
            let mut sound = vec![0.25f32; 96_000];
            for block in sound.chunks_mut(1_024) {
                runtime.process_interleaved_in_place(block);
            }
            sound
        };
        second(&mut runtime);
        assert_eq!(runtime.badge(), CharmBadge::CharmActive);
        runtime.set_thermal_pressure(ThermalPressure::Critical);
        second(&mut runtime); // it fades out
        assert!(second(&mut runtime).iter().all(|sample| *sample == 0.25));
        assert_eq!(runtime.badge(), CharmBadge::CharmShed);
    }

    #[test]
    fn a_charm_is_told_what_is_heard_and_how_late() {
        #[derive(Default)]
        struct Told(Option<(u64, u64)>);
        impl familiar_charm_abi::RuneCharmProcessor for Told {
            fn manifest(&self) -> familiar_charm_abi::CharmManifest<'_> {
                unreachable!()
            }
            fn set_quality(&mut self, _tier: familiar_charm_abi::QualityTier) {}
            fn process_block(
                &mut self,
                _frame: &familiar_charm_abi::MusicalLookaheadFrame,
                _song_left: &mut [f32],
                _song_right: &mut [f32],
                _overlay_left: &mut [f32],
                _overlay_right: &mut [f32],
            ) -> familiar_charm_abi::CharmOutput {
                unreachable!()
            }
            fn process_horizon_block(
                &mut self,
                horizon: &familiar_charm_abi::HorizonClockFrame,
                _song_left: &mut [f32],
                _song_right: &mut [f32],
                _overlay_left: &mut [f32],
                _overlay_right: &mut [f32],
            ) -> (
                familiar_charm_abi::CharmOutput,
                familiar_charm_abi::CharmWireIntent,
                familiar_charm_abi::CharmMaterializationEvent,
            ) {
                self.0 = Some((horizon.presentation_time_ns, horizon.output_latency_ns));
                (
                    familiar_charm_abi::CharmOutput::default(),
                    familiar_charm_abi::CharmWireIntent::None,
                    familiar_charm_abi::CharmMaterializationEvent::None,
                )
            }
        }
        let mut runtime = CharmRuntime::new(48_000, 48);
        let mut tell = |clock: Option<PresentationClock>| {
            if let Some(clock) = clock {
                runtime.set_presentation(clock);
            }
            let mut told = AbiCharmAdapter(Told::default());
            told.process_block(&runtime.lookahead(), &mut [], &mut [], &mut [], &mut []);
            // Two blocks of a millisecond each: one callback can be longer than a charm's block.
            runtime.process_interleaved_in_place(&mut [0.0; 192]);
            told.0.0.unwrap()
        };
        assert_eq!(tell(None), (0, 0));
        assert_eq!(tell(None), (2_000_000, 0));
        let controls = crate::MinstrelControls::default();
        let mut clock = controls.presentation();
        clock.presentation_time_ns = 7_000_000_000;
        clock.output_latency_ns = 200_000_000;
        assert_eq!(tell(Some(clock)), (7_000_000_000, 200_000_000));
        assert_eq!(tell(None), (7_002_000_000, 200_000_000));
    }

    #[test]
    fn beatrify_locks_to_scene_downbeat_across_crossfades_tempo_changes_and_mid_song_enable() {
        let mut runtime = CharmRuntime::new(48_000, 128);
        // Start in Original Mix passthrough while Scene 1 (120 BPM) plays and crosses 25 x 10 ms (480-frame) joins,
        // then enters Scene 2 (90 BPM = 32,000 frames/beat) and listener enables Beatrify mid-scene at frame 31,900.
        let mut clock = PresentationClock::default();
        clock.sample_rate_hz = 48_000;
        clock.scene_beat = Some(SceneBeatSync {
            end_scene_frame: 31_900.0 + 256.0,
            step: 1.0,
            milli_bpm: 90_000,
        });
        runtime.set_mode(CharmMode::Beatrify);
        runtime.set_presentation(clock);

        // Render frames [31_900 .. 32_156) of Scene 2 in one 256-frame callback (two 128-frame sub-blocks).
        // Beat 2 of Scene 2 at 90 BPM is at exact scene frame 32_000 -> index 100 in this buffer!
        let mut buf = vec![0.0_f32; 256 * 2];
        // Prime out the 50 ms enable ramp first on earlier frames so wet_mix is > 0 at frame 32_000.
        let mut warm_clock = clock;
        warm_clock.scene_beat = Some(SceneBeatSync {
            end_scene_frame: 31_900.0,
            step: 1.0,
            milli_bpm: 90_000,
        });
        runtime.set_presentation(warm_clock);
        let mut warm = vec![0.0_f32; 2_500 * 2];
        runtime.process_interleaved_in_place(&mut warm);

        runtime.set_presentation(clock);
        runtime.process_interleaved_in_place(&mut buf);

        for f in 0..100 {
            assert_eq!(
                buf[f * 2],
                0.0,
                "no click before exact scene beat frame 32_000 (f={f})"
            );
        }
        assert!(
            (buf[100 * 2] - 0.2).abs() < 1e-6,
            "beat click starts on exact scene beat frame 32_000, got {}",
            buf[100 * 2]
        );
        assert!(buf[101 * 2] > 0.19 && buf[101 * 2] < buf[100 * 2]);
    }

    #[test]
    fn voice_overlay_matches_across_block_sizes_without_boundary_clicks() {
        let wet = |frames: usize| {
            let mut runtime = CharmRuntime::new(48_000, frames);
            runtime.set_mode(CharmMode::VoiceOverlay);
            let mut sound = vec![0.25_f32; 48_000 * 2];
            for block in sound.chunks_mut(frames * 2) {
                runtime.process_interleaved_in_place(block);
            }
            sound
        };
        let long = wet(1_024);
        let short = wet(128);
        assert_eq!(long.len(), short.len());
        for (idx, (&a, &b)) in long.iter().zip(short.iter()).enumerate() {
            assert!(
                (a - b).abs() < 1e-6,
                "VoiceOverlay block-size mismatch at sample {idx}: {a} vs {b}"
            );
        }
        // Verify smooth continuity across every 128-frame boundary after the 50 ms ramp settles.
        for frame in 2_500..48_000 {
            let delta = (short[frame * 2] - short[(frame - 1) * 2]).abs();
            assert!(
                delta < 0.025,
                "unexpected discontinuity {delta} at frame {frame}"
            );
        }
    }

    #[test]
    fn beatrify_stands_still_when_arriving_song_waits_in_silence() {
        let mut runtime = CharmRuntime::new(48_000, 128);
        runtime.set_mode(CharmMode::Beatrify);
        let mut warm = vec![0.0_f32; 2_500 * 2];
        runtime.process_interleaved_in_place(&mut warm);

        let mut clock = PresentationClock::default();
        clock.sample_rate_hz = 48_000;
        clock.scene_beat = Some(SceneBeatSync {
            end_scene_frame: 24_000.0,
            step: 0.0,
            milli_bpm: 120_000,
        });
        runtime.set_presentation(clock);
        let tick_before = runtime.position_tick;
        let mut silent = vec![0.0_f32; 512 * 2];
        runtime.process_interleaved_in_place(&mut silent);
        assert!(
            silent.iter().all(|&s| s == 0.0),
            "no metronome clicks over network-wait silence"
        );
        assert_eq!(runtime.position_tick, tick_before);
    }
    #[test]
    fn beats_go_on_while_a_passage_plays_again() {
        let bytes: &[u8] = include_bytes!("../tests/two-scenes.sasplay");
        let (song, mut loader) =
            crate::song::open_arriving_song(bytes, &crate::song::PHONE).unwrap();
        // The first scene and its passage from 96,000 to 192,000, and not all of the second.
        while song.loaded().0 < 484_000 {
            loader.step().unwrap();
        }
        let controls = std::sync::Arc::<crate::MinstrelControls>::default();
        let mut process = song.start(crate::song::Ending::Stop, controls.clone());
        let mut buffer = [0.0; 256];
        // To the middle of the third time.
        for block in 1..=2_625_u64 {
            process.render_interleaved(128, 2, &mut buffer);
            let beat = controls.presentation().scene_beat.unwrap();
            let played = block * 128;
            // The entrance comes before the scene, and the passage ends at 192,000 each time.
            if (200_000..).contains(&played) && !played.is_multiple_of(96_000) {
                assert!(song.repeats());
                assert_eq!(beat.step, 1.0, "{played}");
                let at = (beat.end_scene_frame - 96_000.0).rem_euclid(96_000.0);
                let want = (played % 96_000) as f64;
                let apart = (at - want).abs();
                assert!(apart.min(96_000.0 - apart) <= 480.0, "{played}: {at}");
            }
        }
        assert_eq!(song.repeated(), 2);
    }

    /// A tone has no edges of its own: the second difference of its samples is small, and a jump of the sound stands out.
    #[test]
    fn a_dial_that_is_turned_at_once_makes_no_click() {
        const RATE: usize = 48_000;
        let roughest = |samples: &[f32]| {
            samples
                .windows(3)
                .map(|w| (w[0] - 2.0 * w[1] + w[2]).abs())
                .fold(0.0_f32, f32::max)
        };
        for mode in [CharmMode::PocketDub, CharmMode::DeepWorkFocus] {
            for dial in 0..mode.macros().len() as u8 {
                for (from, to) in [(0.0, 1.0), (1.0, 0.0)] {
                    let mut runtime = CharmRuntime::new(RATE as u32, 512);
                    runtime.set_mode(mode);
                    assert!(runtime.set_macro_param(dial, from));
                    let mut sound: Vec<f32> = (0..8 * RATE)
                        .flat_map(|frame| [0.3 * (frame as f32 * 0.02).sin(); 2])
                        .collect();
                    let (before, after) = sound.split_at_mut(4 * RATE * 2);
                    before
                        .chunks_mut(1_024)
                        .for_each(|block| runtime.process_interleaved_in_place(block));
                    assert!(runtime.set_macro_param(dial, to));
                    after
                        .chunks_mut(1_024)
                        .for_each(|block| runtime.process_interleaved_in_place(block));
                    let left: Vec<f32> = sound.as_chunks::<2>().0.iter().map(|p| p[0]).collect();
                    let (calm, turned) = (
                        roughest(&left[2 * RATE..4 * RATE]).max(roughest(&left[7 * RATE..])),
                        roughest(&left[4 * RATE - 2..7 * RATE]),
                    );
                    assert!(
                        turned < calm * 1.5,
                        "{mode:?} dial {dial} from {from} to {to}: {turned} where the tone has {calm}"
                    );
                    assert_eq!(runtime.macro_param(dial), Some(to));
                }
            }
        }
    }

    #[test]
    fn macro_dials_shape_pocket_dub_and_deep_work_and_reset_cleanly() {
        let mut runtime = CharmRuntime::new(48_000, 128);
        assert_eq!(runtime.macro_specs().len(), 0);
        assert!(!runtime.set_macro_param(0, 0.5));

        // 1. Pocket Dub exposes 3 normalized dials and rejects NaN / out-of-range indices.
        runtime.set_mode(CharmMode::PocketDub);
        assert_eq!(runtime.macro_specs().len(), 3);
        assert!(!runtime.set_macro_param(0, f32::NAN));
        assert!(!runtime.set_macro_param(3, 0.5));

        let render_dub = |send_norm: f32| {
            let mut rt = CharmRuntime::new(48_000, 128);
            rt.set_mode(CharmMode::PocketDub);
            assert!(rt.set_macro_param(0, send_norm));
            let mut buf = vec![0.0_f32; 48_000 * 2];
            for frame in 0..4_800 {
                let s = 0.4 * ((frame as f32) * 0.08).sin();
                buf[frame * 2] = s;
                buf[frame * 2 + 1] = s;
            }
            rt.process_interleaved_in_place(&mut buf);
            // Measure echo tail energy between 0.35 s and 0.60 s after dry burst stopped at 0.10 s.
            buf[16_800 * 2..28_800 * 2]
                .iter()
                .map(|x| x * x)
                .sum::<f32>()
        };
        let dry_tail = render_dub(0.0);
        let full_tail = render_dub(1.0);
        assert!(
            dry_tail < 1e-6,
            "zero Echo Send must produce silent dub tail ({dry_tail})"
        );
        assert!(
            full_tail > 1.0,
            "full Echo Send must produce audible dub tail ({full_tail})"
        );

        assert!(runtime.set_macro_param(0, 1.5));
        assert_eq!(runtime.macro_param(0), Some(1.0));
        runtime.reset_macro_params();
        assert!(
            (runtime.macro_param(0).unwrap() - POCKET_DUB_MACROS[0].default_normalized).abs()
                < 1e-6
        );

        // 2. Deep Work Focus exposes 2 normalized dials (Focus Filter + Calm Target).
        runtime.set_mode(CharmMode::DeepWorkFocus);
        assert_eq!(runtime.macro_specs().len(), 2);
        assert!(!runtime.set_macro_param(2, 0.5));

        let render_focus = |depth_norm: f32| {
            let mut rt = CharmRuntime::new(48_000, 128);
            rt.set_mode(CharmMode::DeepWorkFocus);
            assert!(rt.set_macro_param(0, depth_norm));
            let mut buf = vec![0.0_f32; 8_192 * 2];
            for (i, pair) in buf.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                // High-frequency Nyquist/2 tone attenuated strongly by deeper focus filter.
                let hi = if i % 2 == 0 { 0.3 } else { -0.3 };
                pair[0] = hi;
                pair[1] = hi;
            }
            rt.process_interleaved_in_place(&mut buf);
            buf[4_096 * 2..].iter().map(|x| x * x).sum::<f32>()
        };
        let open_energy = render_focus(0.0);
        let deep_energy = render_focus(1.0);
        assert!(
            deep_energy < open_energy * 0.25,
            "max Focus Filter must attenuate high-frequency distraction ({deep_energy} vs {open_energy})"
        );
    }
}
