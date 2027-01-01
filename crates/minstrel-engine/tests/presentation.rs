//! What the clock says is heard, compared with what the same player gives, one frame at a time, without latency.

use std::sync::Arc;

use aethergate::{Io, IoTime, Process};
use minstrel_engine::presentation::PresentationClock;
use minstrel_engine::song::{Ending, PHONE, PlayableSong, open_arriving_song, open_song};
use minstrel_engine::{AudioClip, MinstrelControls, MinstrelProcess, SegmentBank};
use orrery_time::{Grid, MeterChange, PPQ, TempoChange, TempoMap};
use wayfinder::{
    BridgeId, BridgeSpec, SyncRule, ThemeId, ThemeSpec, TransitionEdge, TransitionGraph,
    TransitionKind,
};

const BYTES: &[u8] = include_bytes!("two-scenes.sasplay");

/// Something a listener does before frame `.0` of the output.
type Deed<'a> = (usize, &'a dyn Fn(&MinstrelControls));

/// Plays `frames` in blocks of `block` and keeps the clock of every callback.
fn play(
    mut process: MinstrelProcess,
    controls: &MinstrelControls,
    (rate, block, frames): (u32, usize, usize),
    deeds: &[Deed<'_>],
) -> (Vec<PresentationClock>, Vec<f32>) {
    process.set_host_rate(rate);
    let (mut clocks, mut heard) = (Vec::new(), Vec::new());
    let mut buffer = vec![0.0; block * 2];
    for at in (0..frames).step_by(block) {
        for deed in deeds.iter().filter(|deed| deed.0 == at) {
            deed.1(controls);
        }
        process.render_interleaved(block, 2, &mut buffer);
        clocks.push(controls.presentation());
        heard.extend(buffer.iter().step_by(2));
    }
    (clocks, heard)
}

/// Plays the same twice: frame by frame without latency, which is what every frame is, and in blocks with one. What
/// the second says is heard has to be what the first says that frame is. Gives back the first.
fn same_as_frame_by_frame(
    start: &dyn Fn(Arc<MinstrelControls>) -> MinstrelProcess,
    rate: u32,
    frames: usize,
    deeds: &[Deed<'_>],
    slack: u64,
) -> Vec<PresentationClock> {
    let play = |block: usize, latency: Option<u32>| {
        let controls = Arc::new(MinstrelControls::default());
        controls.set_output_latency_frames(latency);
        play(
            start(Arc::clone(&controls)),
            &controls,
            (rate, block, frames),
            deeds,
        )
        .0
    };
    let single = play(1, None);
    for (frame, clock) in single.iter().enumerate() {
        assert_eq!(clock.audible_frame, frame as u64);
        assert!(!clock.latency_known);
    }
    for (block, latency) in [(128, 0), (128, 9_617), (480, 1_001), (1_920, 12_000)] {
        for clock in play(block, Some(latency)) {
            let truth = &single[clock.audible_frame as usize];
            let what = format!("blocks of {block}, latency {latency}: {clock:?}, not {truth:?}");
            assert_eq!(clock.audible_scene, truth.audible_scene, "{what}");
            let gap = clock.audible_song_frame.abs_diff(truth.audible_song_frame);
            assert!(gap <= slack, "{what}");
            assert_eq!(clock.presentation_time_ns, truth.presentation_time_ns);
            assert!(clock.latency_known && clock.output_latency_frames == latency);
        }
    }
    single
}

fn song() -> PlayableSong {
    open_song(BYTES).unwrap()
}

/// The output frames at which the scene changes.
fn changes(clocks: &[PresentationClock]) -> Vec<(u64, Option<ThemeId>)> {
    clocks
        .windows(2)
        .filter(|pair| pair[0].audible_scene != pair[1].audible_scene)
        .map(|pair| (pair[1].audible_frame, pair[1].audible_scene))
        .collect()
}

/// The song's frame at which its first scene ends and the join to the second begins.
fn first_join(song: &PlayableSong) -> u64 {
    let step = song.song().step(None, 0, Some(1)).unwrap();
    (step.join.frames.len() + step.scene.frames.len()) as u64
}

#[test]
fn a_scene_a_seek_and_a_pause_are_heard_one_latency_after_they_are_rendered() {
    let song = song();
    let start = |controls| song.start(Ending::StartOver, controls);
    let join = first_join(&song);
    let near = |controls: &MinstrelControls| controls.request_seek(join - 12_345);
    let pause = |controls: &MinstrelControls| controls.set_paused(true);
    let resume = |controls: &MinstrelControls| controls.set_paused(false);
    let back = |controls: &MinstrelControls| controls.request_seek(5_000);
    let deeds: [Deed<'_>; 4] = [
        (0, &near),
        (19_200, &pause),
        (28_800, &resume),
        (48_000, &back),
    ];
    let single = same_as_frame_by_frame(&start, 48_000, 57_600, &deeds, 0);

    assert_eq!(
        changes(&single),
        [(12_345, song.theme(1)), (48_000, song.theme(0))]
    );
    let place = |at: usize| single[at].audible_song_frame;
    assert_eq!(place(0), join - 12_345);
    assert_eq!(place(19_200), place(28_800), "the song stands still");
    assert_eq!(place(28_900), place(28_800) + 100);
    assert_eq!(place(48_000), 5_000);
}

#[test]
fn a_song_at_another_rate_or_speed_says_the_same_to_the_nearest_frame() {
    let song = song();
    let join = first_join(&song);
    let near = |controls: &MinstrelControls| controls.request_seek(join - 9_600);
    for (rate, speed) in [(44_100, 1.0), (96_000, 1.0), (48_000, 1.5), (44_100, 0.7)] {
        let start = |controls: Arc<MinstrelControls>| {
            controls.set_playback_rate(speed);
            song.start(Ending::StartOver, controls)
        };
        let single = same_as_frame_by_frame(&start, rate, 38_400, &[(0, &near)], 1);
        let step = 48_000.0 / f64::from(rate) * f64::from(speed);
        let changes = changes(&single);
        assert_eq!(changes.len(), 1);
        let expected = 9_600.0 / step;
        assert!((changes[0].0 as f64 - expected).abs() <= 1.0, "{changes:?}");
        for clock in &single {
            let expected = (join - 9_600) as f64 + clock.audible_frame as f64 * step;
            let gap = clock.audible_song_frame as f64 - expected;
            assert!(gap.abs() < 1.1, "{clock:?}, not {expected}");
        }
    }
}

/// Two themes of one bar with a bridge between them. Each has a level of its own: 0.1, 0.3 and the bridge 0.2.
fn by_level(controls: Arc<MinstrelControls>) -> MinstrelProcess {
    let map = TempoMap::new(
        48_000,
        &[TempoChange::new(0, 120_000)],
        &[MeterChange::new(0, 4, 4)],
    );
    let map = Arc::new(map.unwrap());
    let level = |level: f32, frames: usize| {
        let side = vec![level; frames];
        Arc::new(AudioClip::from_planar(48_000, vec![side.clone(), side]).unwrap())
    };
    let mut bank = SegmentBank::default();
    bank.insert_theme(ThemeId(1), level(0.1, 96_000));
    bank.insert_theme(ThemeId(2), level(0.3, 96_000));
    bank.insert_bridge(BridgeId(10), level(0.2, 24_000));
    let theme = |id| ThemeSpec {
        id: ThemeId(id),
        tempo_map: Arc::clone(&map),
        length_ticks: 4 * PPQ,
        exit_cues: vec![],
        post_exit_tail_frames: 0,
        default_sync: SyncRule::Grid(Grid::Beat),
        autonomous: None,
    };
    let graph = TransitionGraph::new(
        ThemeId(1),
        vec![theme(1), theme(2)],
        vec![BridgeSpec {
            id: BridgeId(10),
            tempo_map: Arc::clone(&map),
            length_ticks: PPQ,
            pre_entry_ticks: 0,
            post_exit_tail_frames: 0,
        }],
        vec![TransitionEdge {
            from: ThemeId(1),
            to: ThemeId(2),
            sync: None,
            kind: TransitionKind::Bridge(BridgeId(10)),
        }],
        vec![],
    );
    MinstrelProcess::new_interactive(graph.unwrap(), bank, 1, controls)
}

#[test]
fn a_theme_is_heard_from_the_frame_where_its_first_sound_begins() {
    let ask = |controls: &MinstrelControls| controls.request_theme(ThemeId(2));
    let single = same_as_frame_by_frame(&by_level, 48_000, 57_600, &[(1_920, &ask)], 0);
    let controls = Arc::new(MinstrelControls::default());
    let process = by_level(Arc::clone(&controls));
    let (_, heard) = play(process, &controls, (48_000, 128, 57_600), &[(1_920, &ask)]);
    let sound = heard.iter().position(|sample| *sample > 0.15).unwrap();
    assert_ne!(sound % 128, 0, "the block's start would do as well");
    assert_eq!(changes(&single), [(sound as u64, Some(ThemeId(2)))]);

    // The same on buses.
    let controls = Arc::new(MinstrelControls::default());
    controls.set_output_latency_frames(Some(3_333));
    let mut process = by_level(Arc::clone(&controls));
    let mut bus = [0.0; 256];
    for block in 0..450 {
        if block == 15 {
            ask(&controls);
        }
        process.render_stem_buses(128, &mut [&mut bus]);
        let clock = controls.presentation();
        let truth = &single[clock.audible_frame as usize];
        assert_eq!(clock.audible_scene, truth.audible_scene);
        assert_eq!(clock.audible_song_frame, truth.audible_song_frame);
    }
}

#[test]
fn a_song_that_has_not_arrived_stands_still() {
    let (song, mut loader) = open_arriving_song(BYTES, &PHONE).unwrap();
    let controls = Arc::new(MinstrelControls::default());
    let mut process = song.start(Ending::StartOver, Arc::clone(&controls));
    let mut buffer = [0.0; 256];
    for _ in 0..200 {
        process.render_interleaved(128, 2, &mut buffer);
    }
    let clock = controls.presentation();
    assert_eq!(
        (clock.audible_frame, clock.audible_song_frame),
        (128 * 199, 0)
    );
    while loader.step().unwrap() {}
    for _ in 0..101 {
        process.render_interleaved(128, 2, &mut buffer);
    }
    let clock = controls.presentation();
    assert_eq!(
        (clock.audible_frame, clock.audible_song_frame),
        (128 * 300, 12_800)
    );
}

#[test]
fn while_a_passage_plays_again_the_song_stands_at_its_end() {
    for (rate, frames) in [(48_000, 128), (48_000, 1_234), (44_100, 128)] {
        let (song, mut loader) = open_arriving_song(BYTES, &PHONE).unwrap();
        while song.loaded().0 < 384_000 + 100_000 {
            loader.step().unwrap();
        }
        let controls = Arc::new(MinstrelControls::default());
        // So that what is heard lies inside a block, not at its edge.
        controls.set_output_latency_frames(Some(437));
        let mut process = song.start(Ending::Stop, Arc::clone(&controls));
        process.set_host_rate(rate);
        let mut buffer = vec![0.0; frames * 2];
        let (mut stood, mut before, mut end) = (0, 0, 0);
        let mut behind = Vec::new();
        for call in 0..rate as usize * 20 / frames {
            process.render_interleaved(frames, 2, &mut buffer);
            let clock = controls.presentation();
            let at = clock.audible_song_frame;
            // How far the song is behind what was heard.
            let heard = clock.audible_frame as f64 * 48_000.0 / f64::from(rate);
            behind.push((at, heard - at as f64));
            assert!(at >= before, "{rate} {frames}: {before} then {at}");
            let most = (frames as f64 * 48_000.0 / f64::from(rate)).ceil() as u64 + 1;
            assert!(at - before <= most, "{rate} {frames}: {before} then {at}");
            if at == before && at > 0 {
                (stood, end) = (stood + 1, at);
            }
            before = at;
            if call == rate as usize * 7 / frames {
                while loader.step().unwrap() {}
            }
        }
        // From its first frame on it is exactly the two passes behind, also where it went on inside a block.
        let last = behind.last().unwrap().1;
        for (at, by) in behind.iter().filter(|(at, _)| *at > end) {
            assert!(
                (by - last).abs() < 2.0,
                "{rate} {frames}: {by} at {at}, then {last}"
            );
        }
        // Two passes of two seconds each, and the song goes on from the passage's end.
        assert_eq!(song.repeated(), 2);
        let seconds = (stood * frames) as f64 / f64::from(rate);
        assert!((seconds - 4.0).abs() < 0.05, "{rate} {frames}: {seconds} s");
        assert!((191_990..=193_000).contains(&end), "{rate} {frames}: {end}");
        assert!(before > end + 400_000, "{before}");
    }
}

#[test]
fn a_song_that_runs_dry_is_heard_to_stop_one_latency_later() {
    for rate in [48_000, 44_100] {
        let (song, mut loader) = open_arriving_song(BYTES, &PHONE).unwrap();
        for _ in 0..40 {
            loader.step().unwrap();
        }
        let controls = Arc::new(MinstrelControls::default());
        controls.set_output_latency_frames(Some(1_280));
        let mut process = song.start(Ending::StartOver, Arc::clone(&controls));
        process.set_host_rate(rate);
        let mut buffer = [0.0; 256];
        let mut heard = Vec::new();
        while heard.len() < 3_000 {
            process.render_interleaved(128, 2, &mut buffer);
            let sounds = buffer.iter().any(|sample| *sample != 0.0);
            heard.push((sounds, controls.presentation().audible_song_frame));
        }
        // The last block with sound, and the song's last frame that had arrived.
        let last = heard.iter().rposition(|block| block.0).unwrap();
        let end = heard.last().unwrap().1;
        assert!(last < 2_900 && end > 1_280, "{last} {end}");
        // The latency is ten blocks: until then the song moves, and from then on it stands.
        assert!(heard[last + 9].1 < end, "{rate}");
        assert!(
            heard[last + 12..].iter().all(|block| block.1 == end),
            "{rate}"
        );
        assert!(
            heard.is_sorted_by_key(|block| block.1),
            "it never goes back"
        );
    }
}

#[test]
fn the_song_frame_is_the_sample_that_sounds() {
    // Every sample says its own place.
    let ramp: Vec<f32> = (0..10_000).map(|i| i as f32 / 20_000.0).collect();
    for looping in [true, false] {
        let clip = AudioClip::from_planar(48_000, vec![ramp.clone(), ramp.clone()]).unwrap();
        let clip = Arc::new(clip);
        let start = |controls| MinstrelProcess::new_linear(Arc::clone(&clip), looping, controls);
        let single = same_as_frame_by_frame(&start, 48_000, 46_080, &[], 0);
        let controls = Arc::new(MinstrelControls::default());
        let (_, heard) = play(
            start(Arc::clone(&controls)),
            &controls,
            (48_000, 128, 46_080),
            &[],
        );
        for (clock, sample) in single
            .iter()
            .zip(heard)
            .take(if looping { 46_080 } else { 10_000 })
        {
            let place = (sample * 20_000.0).round() as u64;
            assert_eq!(clock.audible_song_frame, place, "{clock:?}");
        }
        assert_eq!(
            single[46_079].audible_song_frame,
            if looping { 6_079 } else { 10_000 }
        );
    }
}

#[test]
fn the_latency_is_the_devices_then_the_hosts_then_unknown() {
    let song = song();
    let controls = Arc::new(MinstrelControls::default());
    let mut process = song.start(Ending::StartOver, Arc::clone(&controls));
    let mut buffer = [0.0; 256];
    let mut call = |device_ns: Option<u64>| {
        let time = IoTime::new(0, 0, 0).at_device(device_ns);
        process.process(&mut Io::new(128, 2, &[], &mut buffer, time));
        controls.presentation()
    };
    assert!(!call(None).latency_known);
    controls.set_output_latency_frames(Some(4_800));
    let clock = call(None);
    assert_eq!(
        (clock.latency_known, clock.output_latency_ns),
        (true, 100_000_000)
    );
    let now = runecraft_rt::clock::ticks_to_ns(runecraft_rt::clock::host_ticks());
    // Half a second from now, less what passes until the callback reads the clock.
    let clock = call(Some(now + 500_000_000));
    assert!(
        (20_000..=24_000).contains(&clock.output_latency_frames),
        "{clock:?}"
    );
    assert!(clock.host_ns >= now);
    controls.set_output_latency_frames(None);
    assert!(!call(None).latency_known);
}

#[test]
fn a_process_that_follows_another_runs_its_clock_on() {
    let song = song();
    let controls = Arc::new(MinstrelControls::default());
    controls.set_output_latency_frames(Some(1_000));
    let mut first = song.start(Ending::Stop, Arc::clone(&controls));
    let mut buffer = [0.0; 256];
    for _ in 0..100 {
        first.render_interleaved(128, 2, &mut buffer);
    }
    let before = controls.presentation();
    let mut second = song.start(Ending::Stop, Arc::clone(&controls));
    second.continue_clock(&first);
    second.render_interleaved(128, 2, &mut buffer);
    let after = controls.presentation();
    assert_eq!(after.audible_frame, before.audible_frame + 128);
    assert_eq!(after.audible_song_frame, before.audible_song_frame + 128);
    for _ in 0..8 {
        second.render_interleaved(128, 2, &mut buffer);
    }
    assert_eq!(
        controls.presentation().audible_song_frame,
        24,
        "the second's own"
    );
    second.restart_clock();
    assert_eq!(controls.presentation().rendered_frames, 0);
}

#[test]
fn a_saved_place_is_heard_one_latency_after_it_is_loaded() {
    let song = song();
    let start = |controls: &Arc<MinstrelControls>| {
        controls.set_output_latency_frames(Some(256));
        song.start(Ending::StartOver, Arc::clone(controls))
    };
    let saved = Arc::new(MinstrelControls::default());
    let mut process = start(&saved);
    let mut buffer = [0.0; 256];
    process.seek_frame(first_join(&song) + 100);
    process.render_interleaved(128, 2, &mut buffer);
    let state = process.save_state();

    let controls = Arc::new(MinstrelControls::default());
    let mut process = start(&controls);
    let mut heard = Vec::new();
    for block in 0..8 {
        if block == 4 {
            process.load_state(&state).unwrap();
        }
        process.render_interleaved(128, 2, &mut buffer);
        let clock = controls.presentation();
        heard.push((clock.audible_scene, clock.audible_song_frame));
    }
    let (first, second) = (song.theme(0), song.theme(1));
    assert_eq!(heard[5], (first, 384));
    assert_eq!(heard[6], (second, first_join(&song) + 228));
}

#[test]
fn buses_and_stereo_count_the_same() {
    let song = song();
    let controls = Arc::new(MinstrelControls::default());
    let mut process = song.start(Ending::Stop, Arc::clone(&controls));
    let mut bus = [0.0; 256];
    for block in 1..=10_u64 {
        controls.set_paused(block > 5);
        process.render_stem_buses(128, &mut [&mut bus]);
        assert_eq!(controls.presentation().rendered_frames, block * 128);
    }
    assert_eq!(controls.presentation().audible_song_frame, 640);
}
