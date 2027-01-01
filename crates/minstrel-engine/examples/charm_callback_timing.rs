//! Times a hosted charm at the pace of an audio device, without opening one.
//!
//! A thread wakes once per block, as a device would call it, and gives the host the time the charm
//! really took. Nothing is played: the blocks are thrown away.
//!
//! `cargo run --release -p minstrel-engine --example charm_callback_timing -- [seconds] [frames]`

use std::hint::black_box;
use std::time::{Duration, Instant};

use minstrel_engine::charm_host::{
    BeatrifyCharm, CharmHost, CharmLookaheadFrame, CharmQualityTier, HostedCharm, ThermalPressure,
};
use runecraft_rt::alloc_guard::{GuardedAlloc, allocation_count};

#[global_allocator]
static GUARD: GuardedAlloc = GuardedAlloc;

const RATE: u32 = 48_000;

/// Burns a share of the block that a script sets, then makes the beat overlay.
struct Load {
    beat: BeatrifyCharm,
    burn: Duration,
    runs: u64,
}

impl HostedCharm for Load {
    fn set_quality(&mut self, tier: CharmQualityTier) {
        self.beat.set_quality(tier);
    }

    fn process_block(
        &mut self,
        frame: &CharmLookaheadFrame,
        song_left: &mut [f32],
        song_right: &mut [f32],
        overlay_left: &mut [f32],
        overlay_right: &mut [f32],
    ) {
        let start = Instant::now();
        self.runs += 1;
        self.beat
            .process_block(frame, song_left, song_right, overlay_left, overlay_right);
        while start.elapsed() < self.burn {
            std::hint::spin_loop();
        }
    }
}

fn percentile(sorted: &[u64], per_100_000: usize) -> f64 {
    let at = (sorted.len() * per_100_000)
        .div_ceil(100_000)
        .clamp(1, sorted.len())
        - 1;
    sorted[at] as f64 / 1000.0
}

fn line(name: &str, mut nanos: Vec<u64>) {
    nanos.sort_unstable();
    println!(
        "{name:<34} p50 {:>9.2}  p99 {:>9.2}  p99.9 {:>9.2}  max {:>9.2} us",
        percentile(&nanos, 50_000),
        percentile(&nanos, 99_000),
        percentile(&nanos, 99_900),
        percentile(&nanos, 100_000)
    );
}

/// Share of the block the charm burns, in percent, at a share of the run in permille.
type Script = fn(usize) -> u32;

fn run(name: &str, seconds: usize, frames: usize, script: Script) {
    let blocks = seconds * RATE as usize / frames;
    let period = Duration::from_nanos(frames as u64 * 1_000_000_000 / u64::from(RATE));
    let dry: Vec<f32> = (0..RATE as usize)
        .map(|n| 0.3 * (n as f32 * core::f32::consts::TAU * 100.0 / RATE as f32).sin())
        .collect();
    let mut host = CharmHost::new(RATE, frames);
    let mut charm = Load {
        beat: BeatrifyCharm::new(),
        burn: Duration::ZERO,
        runs: 0,
    };
    let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
    let mut late = Vec::with_capacity(blocks);
    let mut took = Vec::with_capacity(blocks);
    let mut tiers = Vec::with_capacity(64);
    let (mut missed, mut lost, mut run_of_misses, mut worst_run) = (0_u32, 0_u32, 0_u32, 0_u32);
    let mut bad = 0_u32;
    let mut cpu = 0.0;
    let mut tier = CharmQualityTier::Full;
    let frame = CharmLookaheadFrame {
        sample_rate_hz: RATE,
        position_tick: 0,
        milli_bpm: 120_000,
        vocal_occupied: false,
        presentation_time_ns: 0,
        output_latency_ns: 0,
    };

    let allocations = allocation_count();
    let mut due = Instant::now() + period;
    for block in 0..blocks {
        charm.burn = period * script(block * 1000 / blocks) / 100;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let woke = Instant::now();
        let at = block * frames % (dry.len() - frames);
        let song = &dry[at..at + frames];
        host.process_block(
            &mut charm,
            &frame,
            song,
            song,
            &mut left,
            &mut right,
            cpu,
            ThermalPressure::Nominal,
        );
        let end = Instant::now();
        let spent = end - woke;
        cpu = spent.as_secs_f32() / period.as_secs_f32() * 100.0;
        late.push((woke - due.min(woke)).as_nanos() as u64);
        took.push(spent.as_nanos() as u64);
        // One block of buffer: the block has to be ready one period after it was asked for.
        if end > due + period {
            missed += 1;
            run_of_misses += 1;
            worst_run = worst_run.max(run_of_misses);
            lost += 1;
            // A device drops the periods it could not serve and goes on at the next.
            while due + period + period < end {
                due += period;
                lost += 1;
            }
        } else {
            run_of_misses = 0;
        }
        due += period;
        for &sample in &left {
            bad += u32::from(!sample.is_finite() || sample.abs() > 0.9661);
        }
        let now = host.status();
        if now.quality_tier != tier && tiers.len() < tiers.capacity() {
            tier = now.quality_tier;
            tiers.push((block, tier, now.shed_reason));
        }
    }
    let allocated = allocation_count() - allocations;
    black_box(&right);

    println!(
        "\n== {name}: {blocks} blocks of {frames} at {RATE} Hz, period {:.0} us",
        period.as_secs_f64() * 1e6
    );
    line("woke late", late);
    line("callback took", took);
    println!(
        "late callbacks {missed} (longest run {worst_run}), periods without sound {lost}, bad samples {bad}, allocations {allocated}, charm ran {} times",
        charm.runs
    );
    for (block, tier, reason) in tiers {
        let at = block as f64 * period.as_secs_f64();
        println!("  {at:>7.3} s  {tier:?} {reason:?}");
    }
}

/// Cost of the host alone, back to back, so no wake-up is in it.
fn back_to_back(frames: usize) {
    let dry = vec![0.25; frames];
    let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
    let mut host = CharmHost::new(RATE, frames);
    let mut charm = BeatrifyCharm::new();
    let frame = CharmLookaheadFrame {
        sample_rate_hz: RATE,
        position_tick: 0,
        milli_bpm: 120_000,
        vocal_occupied: false,
        presentation_time_ns: 0,
        output_latency_ns: 0,
    };
    println!("\n== back to back, blocks of {frames}, 200 callbacks a sample");
    for (name, load) in [
        ("Full", 10.0),
        ("Reduced", 50.0),
        ("ShedOverlays", 65.0),
        ("BypassDsp", 1000.0),
    ] {
        for _ in 0..200 {
            host.process_block(
                &mut charm,
                &frame,
                &dry,
                &dry,
                &mut left,
                &mut right,
                load,
                ThermalPressure::Nominal,
            );
        }
        assert_eq!(format!("{:?}", host.status().quality_tier), name);
        let mut nanos = Vec::with_capacity(2000);
        for _ in 0..2000 {
            let start = Instant::now();
            for _ in 0..200 {
                host.process_block(
                    &mut charm,
                    &frame,
                    black_box(&dry),
                    &dry,
                    &mut left,
                    &mut right,
                    load,
                    ThermalPressure::Nominal,
                );
            }
            nanos.push(start.elapsed().as_nanos() as u64 / 200);
        }
        line(name, nanos);
    }
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|a| a.parse::<usize>().expect("a number"));
    let seconds = args.next().unwrap_or(15);
    let frames = args.next().unwrap_or(128);
    let period = Duration::from_nanos(frames as u64 * 1_000_000_000 / u64::from(RATE));
    // The schedule an audio device's own thread has.
    let role = runecraft_rt::os::promote_current(runecraft_rt::os::ThreadClass::Realtime {
        period,
        computation: period / 2,
        constraint: period,
    });
    let deadline = role.is_ok();
    println!("deadline schedule granted: {deadline}");
    back_to_back(frames);
    run("light charm", seconds, frames, |_| 10);
    // The charm gets heavier step by step.
    run("rising load", seconds, frames, |at| match at {
        0..200 => 10,
        200..400 => 52,
        400..600 => 64,
        600..800 => 80,
        _ => 10,
    });
    // Ten blocks long each time the charm is called, from a tenth of the run on.
    run("stalling charm", seconds, frames, |at| {
        if at < 100 { 10 } else { 1000 }
    });
}
