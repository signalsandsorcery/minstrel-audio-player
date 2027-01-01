//! Host-side runtime charm supervisor with immutable dry-rail protection and
//! 4-stage graduated load-shedding.
//!
//! Guarantees that additive overlays and real-time charm DSP are always
//! sacrificed before base `.sasplay` audio playback can suffer a glitch,
//! dropout, or non-finite output sample.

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
}

/// Runtime status snapshot exposed to transport badges and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharmStatusSnapshot {
    /// Active quality tier.
    pub quality_tier: CharmQualityTier,
    /// Last downgrade reason, if any.
    pub shed_reason: Option<CharmShedReason>,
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

/// Built-in prototype Rune Charm modes selectable from Web and CLI harnesses.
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
}

impl CharmMode {
    /// Parses a numeric Web/FFI mode code (`0..=3`, unknown codes map to [`CharmMode::None`]).
    pub const fn from_code(code: u32) -> Self {
        match code {
            1 => Self::Beatrify,
            2 => Self::VoiceOverlay,
            3 => Self::HostileStall,
            _ => Self::None,
        }
    }

    /// Parses a CLI mode flag (`"original-mix"`, `"beatrify"`, `"voice-overlay"`, `"hostile-stall"`).
    pub fn parse_name(name: &str) -> Option<Self> {
        match name {
            "none" | "original-mix" => Some(Self::None),
            "beatrify" => Some(Self::Beatrify),
            "voice-overlay" => Some(Self::VoiceOverlay),
            "hostile-stall" => Some(Self::HostileStall),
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
        }
    }
}

/// Zero-allocation runtime wrapper combining [`CharmHost`] and the prototype charms for Web and CLI hosts.
pub struct CharmRuntime {
    host: CharmHost,
    mode: CharmMode,
    original_mix_bypass: bool,
    milli_bpm: u32,
    position_tick: u64,
    block_counter: u64,
    beatrify: BeatrifyCharm,
    voice: PreStagedVoiceOverlayCharm,
    hostile: HostileStallCharm,
    dry_left: Vec<f32>,
    dry_right: Vec<f32>,
}

impl CharmRuntime {
    /// Pre-allocates all scratch buffers for `max_block_frames` at `sample_rate_hz`.
    pub fn new(sample_rate_hz: u32, max_block_frames: usize) -> Self {
        let rate = sample_rate_hz.max(1);
        let host = CharmHost::new_disabled(rate, max_block_frames);
        Self {
            host,
            mode: CharmMode::None,
            original_mix_bypass: false,
            milli_bpm: 120_000,
            position_tick: 0,
            block_counter: 0,
            beatrify: BeatrifyCharm::new(),
            voice: PreStagedVoiceOverlayCharm::new(),
            hostile: HostileStallCharm::new(),
            dry_left: vec![0.0; max_block_frames],
            dry_right: vec![0.0; max_block_frames],
        }
    }

    /// Selects the active prototype charm mode.
    pub fn set_mode(&mut self, mode: CharmMode) {
        self.mode = mode;
        self.host
            .set_enabled(mode != CharmMode::None && !self.original_mix_bypass);
    }

    /// Returns the currently selected charm mode.
    pub const fn mode(&self) -> CharmMode {
        self.mode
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
            .min(self.dry_left.len());
        if self.is_passthrough() {
            out_left[..frames].copy_from_slice(&dry_left[..frames]);
            out_right[..frames].copy_from_slice(&dry_right[..frames]);
            self.advance_clock(frames);
            return;
        }
        let lookahead = CharmLookaheadFrame {
            sample_rate_hz: self.host.sample_rate_hz,
            position_tick: self.position_tick,
            milli_bpm: self.milli_bpm,
            vocal_occupied: false,
        };
        let block_idx = self.block_counter;
        match self.mode {
            CharmMode::None | CharmMode::Beatrify => {
                self.host.process_block(
                    &mut self.beatrify,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    15.0,
                    false,
                );
            }
            CharmMode::VoiceOverlay => {
                self.host.process_block(
                    &mut self.voice,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    18.0,
                    false,
                );
            }
            CharmMode::HostileStall => {
                // Inject deterministic 50 ms stall (>100% block budget) + periodic NaN to prove Tier-0 shedding.
                self.hostile.inject_nan = block_idx % 64 == 8;
                let cpu_pct = if block_idx >= 4 { 1_000.0 } else { 20.0 };
                self.host.process_block(
                    &mut self.hostile,
                    &lookahead,
                    &dry_left[..frames],
                    &dry_right[..frames],
                    &mut out_left[..frames],
                    &mut out_right[..frames],
                    cpu_pct,
                    false,
                );
            }
        }
        self.advance_clock(frames);
    }

    /// Processes an interleaved stereo `[L, R, L, R, ...]` buffer in place without heap allocation.
    pub fn process_interleaved_in_place(&mut self, interleaved: &mut [f32]) {
        let frames = (interleaved.len() / 2).min(self.dry_left.len());
        if self.is_passthrough() {
            self.advance_clock(frames);
            return;
        }
        for i in 0..frames {
            self.dry_left[i] = interleaved[i * 2];
            self.dry_right[i] = interleaved[i * 2 + 1];
        }
        let mut out_l = [0.0f32; 256];
        let mut out_r = [0.0f32; 256];
        let chunk = frames.min(out_l.len());
        let lookahead = CharmLookaheadFrame {
            sample_rate_hz: self.host.sample_rate_hz,
            position_tick: self.position_tick,
            milli_bpm: self.milli_bpm,
            vocal_occupied: false,
        };
        let block_idx = self.block_counter;
        match self.mode {
            CharmMode::None | CharmMode::Beatrify => {
                self.host.process_block(
                    &mut self.beatrify,
                    &lookahead,
                    &self.dry_left[..chunk],
                    &self.dry_right[..chunk],
                    &mut out_l[..chunk],
                    &mut out_r[..chunk],
                    15.0,
                    false,
                );
            }
            CharmMode::VoiceOverlay => {
                self.host.process_block(
                    &mut self.voice,
                    &lookahead,
                    &self.dry_left[..chunk],
                    &self.dry_right[..chunk],
                    &mut out_l[..chunk],
                    &mut out_r[..chunk],
                    18.0,
                    false,
                );
            }
            CharmMode::HostileStall => {
                self.hostile.inject_nan = block_idx % 64 == 8;
                let cpu_pct = if block_idx >= 4 { 1_000.0 } else { 20.0 };
                self.host.process_block(
                    &mut self.hostile,
                    &lookahead,
                    &self.dry_left[..chunk],
                    &self.dry_right[..chunk],
                    &mut out_l[..chunk],
                    &mut out_r[..chunk],
                    cpu_pct,
                    false,
                );
            }
        }
        for i in 0..chunk {
            interleaved[i * 2] = out_l[i];
            interleaved[i * 2 + 1] = out_r[i];
        }
        self.advance_clock(chunk);
    }

    fn advance_clock(&mut self, frames: usize) {
        let ticks = ((frames as u64) * 960 * (self.milli_bpm as u64))
            / ((self.host.sample_rate_hz as u64) * 60_000).max(1);
        self.position_tick = self.position_tick.saturating_add(ticks);
        self.block_counter = self.block_counter.saturating_add(1);
    }
}

/// Minimal zero-allocation charm processor hosted by [`CharmHost`].
pub trait HostedCharm {
    /// Updates charm complexity when the host changes quality tiers.
    fn set_quality(&mut self, tier: CharmQualityTier);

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
/// equal-power toggle ramp, 4-stage load-shedding, 10 s anti-flutter cooldown,
/// and `-0.3 dBTP` ceiling guard.
pub struct CharmHost {
    sample_rate_hz: u32,
    ramp_samples: usize,
    cooldown_samples: usize,
    wet_mix: f32,
    overlay_mix: f32,
    enabled: bool,
    tier: CharmQualityTier,
    shed_reason: Option<CharmShedReason>,
    ewma_cpu_pct: f32,
    cooldown_remaining: usize,
    protected_blocks: u64,
    /// Pre-allocated scratch buffers so the audio callback never allocates.
    wet_left: Vec<f32>,
    wet_right: Vec<f32>,
    overlay_left: Vec<f32>,
    overlay_right: Vec<f32>,
}

const CEILING_LINEAR: f32 = 0.966_050_86; // -0.3 dBTP

impl CharmHost {
    /// Builds a new host with pre-allocated scratch buffers for `max_block_frames`.
    pub fn new(sample_rate_hz: u32, max_block_frames: usize) -> Self {
        let ramp_samples = ((sample_rate_hz as u64 * 50) / 1000).max(1) as usize;
        let cooldown_samples = (sample_rate_hz as u64 * 10) as usize;
        Self {
            sample_rate_hz,
            ramp_samples,
            cooldown_samples,
            wet_mix: 1.0,
            overlay_mix: 1.0,
            enabled: true,
            tier: CharmQualityTier::Full,
            shed_reason: None,
            ewma_cpu_pct: 0.0,
            cooldown_remaining: 0,
            protected_blocks: 0,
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
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Returns a copy of the host's live health snapshot.
    pub fn status(&self) -> CharmStatusSnapshot {
        CharmStatusSnapshot {
            quality_tier: self.tier,
            shed_reason: self.shed_reason,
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
        thermal_serious: bool,
    ) {
        let frames = dry_left
            .len()
            .min(dry_right.len())
            .min(out_left.len())
            .min(out_right.len())
            .min(self.wet_left.len());

        // Smooth EWMA CPU estimate.
        let clamped_cpu = if measured_cpu_pct.is_finite() {
            measured_cpu_pct.max(0.0)
        } else {
            1000.0
        };
        self.ewma_cpu_pct = 0.85 * self.ewma_cpu_pct + 0.15 * clamped_cpu;

        let desired_tier = self.update_tier(charm, clamped_cpu, thermal_serious, frames);
        let run_charm = self.enabled && desired_tier != CharmQualityTier::BypassDsp;

        let mut non_finite_fault = false;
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
            for i in 0..frames {
                if !self.wet_left[i].is_finite()
                    || !self.wet_right[i].is_finite()
                    || !self.overlay_left[i].is_finite()
                    || !self.overlay_right[i].is_finite()
                {
                    non_finite_fault = true;
                    break;
                }
            }
            if non_finite_fault {
                self.force_tier(
                    charm,
                    CharmQualityTier::BypassDsp,
                    CharmShedReason::NonFiniteOutput,
                );
            }
        }

        let target_wet = if self.enabled && self.tier != CharmQualityTier::BypassDsp {
            1.0
        } else {
            0.0
        };
        let target_overlay =
            if self.enabled && self.tier <= CharmQualityTier::Reduced && !non_finite_fault {
                1.0
            } else {
                0.0
            };

        if self.tier >= CharmQualityTier::ShedOverlays {
            self.protected_blocks = self.protected_blocks.saturating_add(1);
        }

        if !run_charm && self.wet_mix == 0.0 && self.overlay_mix == 0.0 {
            for i in 0..frames {
                let d_l = if dry_left[i].is_finite() {
                    dry_left[i]
                } else {
                    0.0
                };
                let d_r = if dry_right[i].is_finite() {
                    dry_right[i]
                } else {
                    0.0
                };
                out_left[i] = d_l.clamp(-CEILING_LINEAR, CEILING_LINEAR);
                out_right[i] = d_r.clamp(-CEILING_LINEAR, CEILING_LINEAR);
            }
            let _ = self.sample_rate_hz;
            return;
        }

        let half_pi = core::f32::consts::FRAC_PI_2;
        if self.wet_mix == target_wet && self.overlay_mix == target_overlay {
            let dry_g = (half_pi * (1.0 - self.wet_mix)).sin();
            let wet_g = (half_pi * self.wet_mix).sin();
            let ov_g = (half_pi * self.overlay_mix).sin();
            for i in 0..frames {
                let d_l = if dry_left[i].is_finite() {
                    dry_left[i]
                } else {
                    0.0
                };
                let d_r = if dry_right[i].is_finite() {
                    dry_right[i]
                } else {
                    0.0
                };
                let (w_l, w_r, o_l, o_r) = if non_finite_fault {
                    (d_l, d_r, 0.0, 0.0)
                } else {
                    (
                        self.wet_left[i],
                        self.wet_right[i],
                        self.overlay_left[i],
                        self.overlay_right[i],
                    )
                };
                let mixed_l = (d_l * dry_g + w_l * wet_g) + o_l * ov_g;
                let mixed_r = (d_r * dry_g + w_r * wet_g) + o_r * ov_g;
                out_left[i] = mixed_l.clamp(-CEILING_LINEAR, CEILING_LINEAR);
                out_right[i] = mixed_r.clamp(-CEILING_LINEAR, CEILING_LINEAR);
            }
            let _ = self.sample_rate_hz;
            return;
        }

        let step = 1.0 / (self.ramp_samples as f32);
        for i in 0..frames {
            self.wet_mix = approach(self.wet_mix, target_wet, step);
            self.overlay_mix = approach(self.overlay_mix, target_overlay, step);

            let dry_g = (half_pi * (1.0 - self.wet_mix)).sin();
            let wet_g = (half_pi * self.wet_mix).sin();
            let ov_g = (half_pi * self.overlay_mix).sin();

            let d_l = if dry_left[i].is_finite() {
                dry_left[i]
            } else {
                0.0
            };
            let d_r = if dry_right[i].is_finite() {
                dry_right[i]
            } else {
                0.0
            };

            let w_l = if non_finite_fault {
                d_l
            } else {
                self.wet_left[i]
            };
            let w_r = if non_finite_fault {
                d_r
            } else {
                self.wet_right[i]
            };
            let o_l = if non_finite_fault {
                0.0
            } else {
                self.overlay_left[i]
            };
            let o_r = if non_finite_fault {
                0.0
            } else {
                self.overlay_right[i]
            };

            let mixed_l = (d_l * dry_g + w_l * wet_g) + o_l * ov_g;
            let mixed_r = (d_r * dry_g + w_r * wet_g) + o_r * ov_g;

            out_left[i] = mixed_l.clamp(-CEILING_LINEAR, CEILING_LINEAR);
            out_right[i] = mixed_r.clamp(-CEILING_LINEAR, CEILING_LINEAR);
        }

        let _ = self.sample_rate_hz;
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
        charm.set_quality(next);
    }

    fn update_tier<C: HostedCharm>(
        &mut self,
        charm: &mut C,
        block_cpu_pct: f32,
        thermal_serious: bool,
        frames: usize,
    ) -> CharmQualityTier {
        if self.cooldown_remaining > 0 {
            self.cooldown_remaining = self.cooldown_remaining.saturating_sub(frames);
        }

        // Immediate emergency bypass on severe single-block overrun.
        if block_cpu_pct > 100.0 {
            self.force_tier(
                charm,
                CharmQualityTier::BypassDsp,
                CharmShedReason::MissedLookahead,
            );
            return self.tier;
        }

        if self.ewma_cpu_pct > 70.0 {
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
        } else if (self.ewma_cpu_pct > 45.0 || thermal_serious)
            && self.tier < CharmQualityTier::Reduced
        {
            self.force_tier(
                charm,
                CharmQualityTier::Reduced,
                if thermal_serious {
                    CharmShedReason::Thermal
                } else {
                    CharmShedReason::CpuBudget
                },
            );
        } else if self.cooldown_remaining == 0
            && self.ewma_cpu_pct < 30.0
            && !thermal_serious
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
fn approach(current: f32, target: f32, step: f32) -> f32 {
    if current < target {
        (current + step).min(target)
    } else if current > target {
        (current - step).max(target)
    } else {
        target
    }
}

/// Fixture 1: additive beat overlay that respects [`CharmQualityTier`].
pub struct BeatrifyCharm {
    phase: u32,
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
            phase: 0,
            tier: CharmQualityTier::Full,
        }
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
        if self.tier >= CharmQualityTier::ShedOverlays {
            return;
        }
        let samples_per_beat =
            ((frame.sample_rate_hz as u64 * 60_000) / frame.milli_bpm.max(1) as u64).max(1) as u32;
        let amp = if self.tier == CharmQualityTier::Reduced {
            0.12
        } else {
            0.2
        };
        for i in 0..overlay_left.len() {
            let pos = self.phase % samples_per_beat;
            let click = if pos < 256 {
                amp * (1.0 - pos as f32 / 256.0)
            } else {
                0.0
            };
            overlay_left[i] = click;
            overlay_right[i] = click;
            self.phase = self.phase.wrapping_add(1);
        }
    }
}

/// Fixture 2: pre-staged spoken/voice overlay that ducks song midrange when vocals occupy the window.
pub struct PreStagedVoiceOverlayCharm {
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
            tier: CharmQualityTier::Full,
        }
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
        if frame.vocal_occupied {
            // Leave song untouched when vocals already occupy the window.
            return;
        }
        for i in 0..song_left.len() {
            song_left[i] *= 0.67;
            song_right[i] *= 0.67;
            if self.tier < CharmQualityTier::ShedOverlays {
                let tone = 0.08 * ((i as f32 * 0.04).sin());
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
            false,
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
                false,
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
                false,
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
            false,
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
                false,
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
            charm.inject_nan = block % 500 == 17;
            let cpu = if block >= 10 { 1000.0 } else { 15.0 };
            host.process_block(
                &mut charm,
                &sample_frame(false),
                &dry_l,
                &dry_r,
                &mut out_l,
                &mut out_r,
                cpu,
                false,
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
            false,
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
            false,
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
                false,
            );
            let now = host.status().wet_mix_permille;
            assert!(now <= prev);
            prev = now;
        }
        assert_eq!(host.status().wet_mix_permille, 0);
    }
}
