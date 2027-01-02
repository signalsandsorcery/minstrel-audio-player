//! A change of a stem's level is never heard as a click: it takes 20 ms, in every way to play and to render, and ends exactly
//! where it was asked to. The sound is one that does not move by itself, so every difference between two frames is the change's.

#[allow(dead_code)]
mod one_scene;

use std::sync::Arc;

use minstrel_engine::song::{Ending, open_song};
use minstrel_engine::{
    ArrangementBank, AudioClip, MinstrelControls, MinstrelProcess, SegmentBank, StemControl,
    StemTrack,
};
use orrery_time::{Grid, MeterChange, PPQ, TempoChange, TempoMap};
use procession::{
    AudioId, AudioSource, Caps, Config, Lane, LaneId, LaneKind, Plan, Player as Timeliner,
    PlayerCaps, Region, RegionId, Sequencer, Source, TestMap, Timeline, Window,
};
use wayfinder::{MacroId, MacroTarget, SyncRule, ThemeId, ThemeSpec, TransitionGraph};

const RATE: u32 = 48_000;
/// The level of each of the two stems.
const STILL: f32 = 0.25;
/// 20 ms.
const RAMP: usize = 960;
const SECONDS: usize = 4;

fn still() -> Arc<AudioClip> {
    let sound = vec![STILL; RATE as usize * SECONDS];
    Arc::new(AudioClip::from_planar(RATE, vec![sound.clone(), sound]).unwrap())
}

struct Player {
    process: MinstrelProcess,
    controls: Arc<MinstrelControls>,
    tracks: Vec<Arc<StemControl>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Song {
    /// One file.
    Linear,
    /// A finished song, of one sound.
    Finished,
    /// Two stems with a control each.
    Tracks,
    /// A timeline of two lanes with a control each.
    Timeline,
    /// A scene of two stems, and a macro for the second of them.
    Scenes,
}

impl Song {
    fn is_one_sound(self) -> bool {
        matches!(self, Self::Linear | Self::Finished)
    }
}

/// Lanes that play from a bar each to the end.
fn timeline(
    tracks: &[Arc<StemControl>],
    from: &[i64],
    controls: &Arc<MinstrelControls>,
) -> MinstrelProcess {
    const BAR: i64 = 4 * procession::PPQ;
    let frames = u64::from(RATE) * SECONDS as u64;
    let mut bank = ArrangementBank::default();
    let mut song = Timeline::default();
    for (number, (control, bar)) in tracks.iter().zip(from).enumerate() {
        let number = number as u32 + 1;
        let id = AudioId(number);
        let source = Source::Audio {
            id,
            window: Window::at(0),
        };
        let region = Region::new(RegionId(number), bar * BAR, (2 - bar) * BAR, source);
        let lane = Lane::new(LaneId(number), LaneKind::Audio).with_region(region);
        song.lanes.push(lane);
        song.sources.push(AudioSource {
            id,
            frames,
            sample_rate: RATE,
        });
        bank.insert_region(RegionId(number), still());
        bank.insert_lane(LaneId(number), Arc::clone(control));
    }
    let config = Config::defaults(RATE, 512, Caps::fitting(&song));
    let mut sequencer = Sequencer::new(config, Arc::new(TestMap::new(RATE, 120_000))).unwrap();
    sequencer.set_timeline(&song, 0).unwrap();
    sequencer.play(0).unwrap();
    let mut player = Timeliner::new(PlayerCaps {
        queued_events: 256,
        held_notes: 16,
        lanes: 4,
    });
    let mut plan = Plan::with_capacity(256);
    while !sequencer.compile(frames, &mut plan).unwrap().complete {}
    for &event in plan.events() {
        player.push(event).unwrap();
    }
    MinstrelProcess::new_arrangement(player, bank, Arc::clone(controls))
}

fn player(song: Song) -> Player {
    let controls = Arc::new(MinstrelControls::default());
    let tracks: Vec<_> = (0..2).map(|_| Arc::new(StemControl::default())).collect();
    let process = match song {
        Song::Linear => MinstrelProcess::new_linear(still(), true, Arc::clone(&controls)),
        Song::Finished => {
            let frames = RATE as usize * SECONDS;
            let sound = vec![(STILL * 32_768.0) as i32; frames * 2];
            let song = open_song(&one_scene::song(&sound, None, false)).unwrap();
            song.start(Ending::Stop, Arc::clone(&controls))
        }
        Song::Tracks => {
            let stems = tracks.iter().map(|control| StemTrack {
                clip: still(),
                control: Arc::clone(control),
            });
            MinstrelProcess::new_multistem(stems.collect(), true, Arc::clone(&controls))
        }
        Song::Timeline => timeline(&tracks, &[0, 0], &controls),
        Song::Scenes => {
            let scene = ThemeSpec {
                id: ThemeId(1),
                tempo_map: Arc::new(
                    TempoMap::new(
                        RATE,
                        &[TempoChange::new(0, 120_000)],
                        &[MeterChange::new(0, 4, 4)],
                    )
                    .unwrap(),
                ),
                length_ticks: 8 * PPQ,
                exit_cues: vec![],
                post_exit_tail_frames: 0,
                default_sync: SyncRule::Grid(Grid::Bar),
                autonomous: None,
            };
            let fader = MacroTarget {
                macro_id: MacroId(0),
                target_node: 1,
                param_index: 0,
                min_value: 0.0,
                max_value: 1.0,
            };
            let graph = TransitionGraph::new(ThemeId(1), vec![scene], vec![], vec![], vec![fader]);
            let mut bank = SegmentBank::default();
            bank.insert_theme_stems(ThemeId(1), vec![still(), still()]);
            MinstrelProcess::new_interactive(graph.unwrap(), bank, 1, Arc::clone(&controls))
        }
    };
    Player {
        process,
        controls,
        tracks,
    }
}

/// The left side of what is played in blocks of `block` frames: as stereo, or the sum of the stems' own buses.
fn play(player: &mut Player, frames: usize, block: usize, buses: bool) -> Vec<f32> {
    let mut heard = Vec::with_capacity(frames);
    while heard.len() < frames {
        let mut sides = [vec![0.0f32; block * 2], vec![0.0f32; block * 2]];
        if buses {
            let [a, b] = &mut sides;
            player
                .process
                .render_stem_buses(block, &mut [a.as_mut_slice(), b.as_mut_slice()]);
        } else {
            player.process.render_interleaved(block, 2, &mut sides[0]);
        }
        heard.extend((0..block).map(|i| sides[0][i * 2] + sides[1][i * 2]));
    }
    heard
}

fn largest_step(heard: &[f32]) -> f32 {
    heard
        .windows(2)
        .map(|two| (two[1] - two[0]).abs())
        .fold(0.0, f32::max)
}

type Change = fn(&Player);

/// What can be turned, in which songs, and how much of the sound of two stems is left then.
const CHANGES: &[(&str, &[Song], Change, f32)] = &[
    (
        "gain to nothing",
        &[
            Song::Linear,
            Song::Finished,
            Song::Tracks,
            Song::Timeline,
            Song::Scenes,
        ],
        |p| p.controls.set_stem_gain(0, 0.0),
        0.5,
    ),
    (
        "gain to a third",
        &[
            Song::Linear,
            Song::Finished,
            Song::Tracks,
            Song::Timeline,
            Song::Scenes,
        ],
        |p| p.controls.set_stem_gain(0, 1.0 / 3.0),
        2.0 / 3.0,
    ),
    (
        "mute",
        &[
            Song::Linear,
            Song::Finished,
            Song::Tracks,
            Song::Timeline,
            Song::Scenes,
        ],
        |p| p.controls.set_stem_muted(0, true),
        0.5,
    ),
    (
        "a track's own gain",
        &[Song::Tracks, Song::Timeline],
        |p| p.tracks[1].set_gain(0.0),
        0.5,
    ),
    (
        "a track's own mute",
        &[Song::Tracks, Song::Timeline],
        |p| p.tracks[1].set_mute(true),
        0.5,
    ),
    (
        "a track's solo",
        &[Song::Tracks, Song::Timeline],
        |p| p.tracks[0].set_solo(true),
        0.5,
    ),
    (
        "macro",
        &[Song::Scenes],
        |p| p.controls.set_macro(MacroId(0), 0.0),
        0.5,
    ),
];

#[test]
fn no_change_of_a_level_is_heard_as_a_click_and_each_ends_where_it_was_asked_to() {
    for &(what, songs, change, left) in CHANGES {
        for &song in songs {
            for buses in [false, true] {
                for speed in [1.0, 0.9] {
                    let name = format!("{what}, {song:?}, buses {buses}, speed {speed}");
                    let mut player = player(song);
                    player.controls.set_playback_rate(speed);
                    let before = play(&mut player, 24_000, 480, buses);
                    let whole = if song.is_one_sound() {
                        STILL
                    } else {
                        2.0 * STILL
                    };
                    assert!(
                        (before[23_999] - whole).abs() < 1e-5,
                        "{name}: {}",
                        before[23_999]
                    );
                    change(&player);
                    let after = play(&mut player, 4_800, 480, buses);
                    let all = [&before[12_000..], &after].concat();
                    let step = largest_step(&all);
                    assert!(step < whole / RAMP as f32 * 1.1, "{name}: a step of {step}");
                    let left = if song.is_one_sound() {
                        (left - 0.5) * 2.0
                    } else {
                        left
                    };
                    let end = after[4_799];
                    assert!((end - whole * left).abs() < 1e-5, "{name}: ends at {end}");
                    let middle = after[RAMP / 2];
                    let half = whole * (1.0 + left) / 2.0;
                    assert!(
                        (middle - half).abs() < 0.05,
                        "{name}: {middle} on half the way"
                    );
                    assert_eq!(largest_step(&after[1_440..]), 0.0, "{name}: it is over");
                }
            }
        }
    }
}

#[test]
fn a_level_that_turns_back_on_the_way_has_no_step_either() {
    for buses in [false, true] {
        let mut player = player(Song::Scenes);
        let mut heard = play(&mut player, 9_600, 128, buses);
        for round in 0..40 {
            player.controls.set_stem_muted(0, round % 2 == 0);
            player
                .controls
                .set_macro(MacroId(0), [0.0, 0.7, 1.0][round % 3]);
            heard.extend(play(&mut player, 256, 128, buses));
        }
        let step = largest_step(&heard[4_800..]);
        assert!(step < 2.0 * STILL / RAMP as f32 * 1.1, "a step of {step}");
    }
}

#[test]
fn the_size_of_the_blocks_changes_no_sample() {
    for buses in [false, true] {
        let turned = |block| {
            let mut player = player(Song::Scenes);
            let mut heard = play(&mut player, 9_600, block, buses);
            player.controls.set_stem_gain(1, 0.2);
            player.controls.set_macro(MacroId(0), 0.5);
            heard.extend(play(&mut player, 4_800, block, buses));
            heard
        };
        assert_eq!(turned(64), turned(480), "buses {buses}");
    }
}

#[test]
fn what_is_set_before_the_first_sound_holds_from_the_first_sound() {
    for buses in [false, true] {
        for song in [
            Song::Linear,
            Song::Finished,
            Song::Tracks,
            Song::Timeline,
            Song::Scenes,
        ] {
            let mut player = player(song);
            player.controls.set_stem_muted(0, true);
            player.controls.set_macro(MacroId(0), 0.0);
            let left = if matches!(song, Song::Tracks | Song::Timeline) {
                STILL
            } else {
                0.0
            };
            let heard = play(&mut player, 9_600, 480, buses);
            let most = heard.iter().fold(0.0f32, |most, one| most.max(one.abs()));
            assert!(
                (most - left).abs() < 1e-5,
                "{song:?}, buses {buses}: {most}"
            );
        }
    }
}

#[test]
fn a_stem_of_a_timeline_is_a_lane_and_not_what_happens_to_play_first() {
    let controls = Arc::new(MinstrelControls::default());
    let tracks: Vec<_> = (0..2).map(|_| Arc::new(StemControl::default())).collect();
    // The second lane begins first.
    let mut player = Player {
        process: timeline(&tracks, &[1, 0], &controls),
        controls,
        tracks,
    };
    player.controls.set_stem_gain(1, 0.5);
    let heard = play(&mut player, 150_000, 128, false);
    assert!(
        (heard[48_000] - 0.5 * STILL).abs() < 1e-5,
        "{}",
        heard[48_000]
    );
    assert!(
        (heard[140_000] - 1.5 * STILL).abs() < 1e-5,
        "{}",
        heard[140_000]
    );
}
