//! What a listener hears while a charm is stopped, shed or switched off: no
//! non-finite sample, no replayed block, no step that the song itself does not have.

use familiar_charm_abi::{
    CharmManifest, CharmOutput, MusicalLookaheadFrame, QualityTier, RuneCharmProcessor,
};
use minstrel_engine::charm_host::{
    AbiCharmAdapter, CharmHost, CharmLookaheadFrame, CharmQualityTier, CharmShedReason,
    HostedCharm, ThermalPressure,
};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;

/// Turns the song down by a fixed gain, adds a steady overlay, and fails on request.
struct Probe {
    gain: f32,
    overlay: f32,
    nan: bool,
    gives_up: bool,
    runs: u32,
    tier: CharmQualityTier,
}

impl Probe {
    fn new(gain: f32, overlay: f32) -> Self {
        Self {
            gain,
            overlay,
            nan: false,
            gives_up: false,
            runs: 0,
            tier: CharmQualityTier::Full,
        }
    }
}

impl HostedCharm for Probe {
    fn set_quality(&mut self, tier: CharmQualityTier) {
        self.tier = tier;
    }

    fn failed(&self) -> bool {
        self.gives_up
    }

    fn process_block(
        &mut self,
        _frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        self.runs += 1;
        if self.gives_up {
            return; // the song as it is, and no overlay
        }
        for s in song_left.iter_mut().chain(song_right.iter_mut()) {
            *s *= self.gain;
        }
        if self.tier < CharmQualityTier::ShedOverlays {
            overlay_left.fill(self.overlay);
            overlay_right.fill(self.overlay);
        }
        if self.nan {
            song_left[0] = f32::NAN;
            overlay_right[0] = f32::INFINITY;
        }
    }
}

/// A slow sine, so every step in the output that is not the song's own stands out.
struct Rig {
    host: CharmHost,
    at: usize,
    out: Vec<f32>,
    dry: Vec<f32>,
}

impl Rig {
    fn new() -> Self {
        Self {
            host: CharmHost::new(RATE, BLOCK),
            at: 0,
            out: Vec::new(),
            dry: Vec::new(),
        }
    }

    fn block(&mut self, charm: &mut Probe, frames: usize, cpu: f32) {
        let dry: Vec<f32> = (self.at..self.at + frames)
            .map(|n| 0.3 * (n as f32 * core::f32::consts::TAU * 100.0 / RATE as f32).sin())
            .collect();
        self.at += frames;
        let (mut l, mut r) = (vec![9.0; frames], vec![9.0; frames]);
        let frame = CharmLookaheadFrame {
            sample_rate_hz: RATE,
            position_tick: 0,
            milli_bpm: 120_000,
            vocal_occupied: false,
            presentation_time_ns: 0,
            output_latency_ns: 0,
        };
        self.host.process_block(
            charm,
            &frame,
            &dry,
            &dry,
            &mut l,
            &mut r,
            cpu,
            ThermalPressure::Nominal,
        );
        assert!(
            l.iter().chain(&r).all(|s| s.is_finite()),
            "non-finite at frame {}",
            self.at
        );
        self.out.extend(l);
        self.dry.extend(dry);
    }

    fn blocks(&mut self, charm: &mut Probe, count: usize, cpu: f32) {
        for _ in 0..count {
            self.block(charm, BLOCK, cpu);
        }
    }

    /// Song at 100 Hz moves under 0.004 a sample; a 50 ms fade adds under 0.001.
    fn assert_no_step(&self) {
        for (n, w) in self.out.windows(2).enumerate() {
            assert!(
                (w[1] - w[0]).abs() < 0.008,
                "step of {} at frame {}",
                w[1] - w[0],
                n + 1
            );
        }
    }
}

#[test]
fn a_charm_that_turns_non_finite_leaves_no_trace_in_the_output() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    charm.nan = true;
    let runs = charm.runs;
    rig.blocks(&mut charm, 40, 10.0);
    assert_eq!(charm.runs, runs + 1, "the fault really ran, once");
    assert_eq!(rig.host.status().quality_tier, CharmQualityTier::BypassDsp);
    rig.assert_no_step();
    let tail = rig.out.len() - BLOCK;
    assert_eq!(rig.out[tail..], rig.dry[tail..]);
}

#[test]
fn an_overrun_fades_to_the_song_and_replays_nothing() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    rig.blocks(&mut charm, 40, 1000.0);
    rig.assert_no_step();
    let tail = rig.out.len() - BLOCK;
    assert_eq!(rig.out[tail..], rig.dry[tail..]);
}

#[test]
fn switching_off_and_on_again_makes_no_step() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    rig.host.set_enabled(false);
    rig.blocks(&mut charm, 40, 10.0);
    let runs = charm.runs;
    rig.blocks(&mut charm, 4, 10.0);
    assert_eq!(charm.runs, runs, "a charm that is faded out costs nothing");
    rig.host.set_enabled(true);
    rig.blocks(&mut charm, 40, 10.0);
    rig.assert_no_step();
}

#[test]
fn shed_overlays_fade_instead_of_being_cut() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(1.0, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    rig.blocks(&mut charm, 60, 66.0);
    assert_eq!(
        rig.host.status().quality_tier,
        CharmQualityTier::ShedOverlays
    );
    assert_eq!(charm.tier, CharmQualityTier::ShedOverlays);
    rig.assert_no_step();
}

#[test]
fn a_transparent_charm_is_not_louder_while_it_fades() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(1.0, 0.0));
    rig.blocks(&mut charm, 20, 10.0);
    rig.host.set_enabled(false);
    rig.blocks(&mut charm, 40, 10.0);
    let worst = rig
        .out
        .iter()
        .zip(&rig.dry)
        .map(|(o, d)| (o - d).abs())
        .fold(0.0, f32::max);
    assert!(worst < 1e-5, "off by {worst}");
}

#[test]
fn a_block_longer_than_promised_still_carries_the_song() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    rig.block(&mut charm, 4096, 10.0);
    rig.blocks(&mut charm, 40, 10.0);
    rig.assert_no_step();
}

#[test]
fn a_hot_device_reduces_the_charm_until_it_has_cooled_down() {
    let (mut host, mut charm) = (CharmHost::new(RATE, BLOCK), Probe::new(1.0, 0.0));
    let frame = CharmLookaheadFrame {
        sample_rate_hz: RATE,
        position_tick: 0,
        milli_bpm: 120_000,
        vocal_occupied: false,
        presentation_time_ns: 0,
        output_latency_ns: 0,
    };
    let (dry, mut l, mut r) = (vec![0.1; BLOCK], vec![0.0; BLOCK], vec![0.0; BLOCK]);
    let mut seconds = |host: &mut CharmHost, count: usize, hot: ThermalPressure| {
        for _ in 0..count * RATE as usize / BLOCK {
            host.process_block(&mut charm, &frame, &dry, &dry, &mut l, &mut r, 5.0, hot);
        }
        (host.status().quality_tier, host.status().shed_reason)
    };
    let reduced = (CharmQualityTier::Reduced, Some(CharmShedReason::Thermal));
    assert_eq!(seconds(&mut host, 1, ThermalPressure::Serious), reduced);
    assert_eq!(
        seconds(&mut host, 15, ThermalPressure::Serious),
        reduced,
        "still hot after the cooldown"
    );
    assert_eq!(
        seconds(&mut host, 1, ThermalPressure::Nominal),
        (CharmQualityTier::Full, None)
    );
    let bypassed = (CharmQualityTier::BypassDsp, Some(CharmShedReason::Thermal));
    assert_eq!(seconds(&mut host, 1, ThermalPressure::Critical), bypassed);
    assert_eq!(seconds(&mut host, 9, ThermalPressure::Nominal), bypassed);
    assert_eq!(
        seconds(&mut host, 2, ThermalPressure::Nominal),
        (CharmQualityTier::Full, None)
    );
}

/// Blocks in a second.
const SECOND: usize = RATE as usize / BLOCK;
/// Twelve seconds of low load: longer than the cooldown.
const COOLED_DOWN: usize = 12 * SECOND;

fn stays_off_until_switched_on(rig: &mut Rig, charm: &mut Probe, reason: CharmShedReason) {
    let runs = charm.runs;
    rig.blocks(charm, COOLED_DOWN, 5.0);
    rig.host.set_enabled(true);
    rig.blocks(charm, 10, 5.0);
    let status = rig.host.status();
    assert_eq!((status.latched, status.shed_reason), (true, Some(reason)));
    assert_eq!(charm.runs, runs, "tried again without being asked");

    rig.host.set_enabled(false);
    rig.host.set_enabled(true);
    rig.blocks(charm, 40, 5.0);
    let status = rig.host.status();
    assert_eq!((status.latched, status.shed_reason), (false, None));
    assert_eq!(status.quality_tier, CharmQualityTier::Full);
    assert_eq!(charm.runs, runs + 40);
    rig.assert_no_step();
}

#[test]
fn a_missed_deadline_stops_a_charm_at_once_and_it_comes_back_after_the_cooldown() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    miss(&mut rig, &mut charm, false);
    let runs = charm.runs;
    rig.blocks(&mut charm, 9 * SECOND, 5.0);
    assert_eq!(charm.runs, runs, "tried again before the cooldown was over");
    rig.blocks(&mut charm, 2 * SECOND, 5.0);
    let status = rig.host.status();
    assert_eq!(
        (status.quality_tier, status.shed_reason),
        (CharmQualityTier::Full, None)
    );
    assert!(charm.runs > runs);
    rig.assert_no_step();
}

#[test]
fn a_third_missed_deadline_keeps_a_charm_off() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    for _ in 0..2 {
        miss(&mut rig, &mut charm, false);
        rig.blocks(&mut charm, COOLED_DOWN, 5.0);
    }
    miss(&mut rig, &mut charm, true);
    stays_off_until_switched_on(&mut rig, &mut charm, CharmShedReason::MissedLookahead);
    // Switched on again, it starts with a clean sheet.
    miss(&mut rig, &mut charm, false);
}

#[test]
fn a_miss_now_and_then_never_adds_up() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    for _ in 0..5 {
        rig.blocks(&mut charm, 61 * SECOND, 5.0);
        miss(&mut rig, &mut charm, false);
    }
}

#[test]
fn a_late_callback_while_the_charm_is_stopped_is_not_its_fault() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    rig.blocks(&mut charm, 5, 101.0);
    assert!(!rig.host.status().latched);
    rig.blocks(&mut charm, COOLED_DOWN, 5.0);
    assert_eq!(rig.host.status().quality_tier, CharmQualityTier::Full);
}

/// One late block: the charm stops at once, for good or not.
fn miss(rig: &mut Rig, charm: &mut Probe, for_good: bool) {
    let runs = charm.runs;
    rig.blocks(charm, 1, 101.0);
    let status = rig.host.status();
    assert_eq!(
        (status.quality_tier, status.shed_reason, status.latched),
        (
            CharmQualityTier::BypassDsp,
            Some(CharmShedReason::MissedLookahead),
            for_good
        )
    );
    assert_eq!(charm.runs, runs, "it ran in the block after the late one");
}

#[test]
fn a_non_finite_sample_keeps_a_charm_off() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    charm.nan = true;
    rig.blocks(&mut charm, 1, 10.0);
    charm.nan = false;
    stays_off_until_switched_on(&mut rig, &mut charm, CharmShedReason::NonFiniteOutput);
}

#[test]
fn a_charm_that_gives_up_in_a_block_stays_off() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    charm.gives_up = true;
    rig.blocks(&mut charm, 1, 10.0);
    charm.gives_up = false;
    stays_off_until_switched_on(&mut rig, &mut charm, CharmShedReason::Failed);
}

#[test]
fn the_host_hears_from_an_abi_charm_that_it_gave_up() {
    struct GaveUp(bool);
    impl RuneCharmProcessor for GaveUp {
        fn manifest(&self) -> CharmManifest<'_> {
            unreachable!("the host does not ask")
        }
        fn set_quality(&mut self, _: QualityTier) {}
        fn failed(&self) -> bool {
            self.0
        }
        fn process_block(
            &mut self,
            _: &MusicalLookaheadFrame,
            _: &mut [f32],
            _: &mut [f32],
            _: &mut [f32],
            _: &mut [f32],
        ) -> CharmOutput {
            CharmOutput::default()
        }
    }
    assert!(AbiCharmAdapter(GaveUp(true)).failed());
    assert!(!AbiCharmAdapter(GaveUp(false)).failed());
}

#[test]
fn a_block_longer_than_promised_keeps_a_charm_off() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 20, 10.0);
    rig.block(&mut charm, 4096, 10.0);
    stays_off_until_switched_on(&mut rig, &mut charm, CharmShedReason::OversizedBlock);
}

#[test]
fn a_charm_shed_early_for_load_comes_back_by_itself() {
    let (mut rig, mut charm) = (Rig::new(), Probe::new(0.5, 0.1));
    rig.blocks(&mut charm, 60, 90.0);
    let status = rig.host.status();
    assert_eq!(
        (status.quality_tier, status.latched),
        (CharmQualityTier::BypassDsp, false)
    );
    rig.blocks(&mut charm, COOLED_DOWN, 5.0);
    assert_eq!(rig.host.status().quality_tier, CharmQualityTier::Full);
    rig.assert_no_step();
}
