//! A song with several sounds between the same two scenes: each time another one plays, whole, and every way to open the song
//! plays the same for the same seed.
//!
//! Every sound of the song is one number all along, so what plays is read off the output.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use minstrel_engine::song::{
    ArrivingSong, Ending, Loader, PHONE, PlayableSong, RATE, open_arriving_song, open_song,
    open_streaming_song,
};
use minstrel_engine::{MinstrelControls, MinstrelProcess};
use runepact_container::{sha256_hex, write_sasplay_archive};
use serde_json::{Value, json};

const SCENE: usize = 24_000;
/// What is cut off both scenes at a way with a sound of its own: a tenth of a beat.
const CUT: usize = 2_400;
/// Number and frames of each way from `a` to `b` and from `b` to `a`.
const THERE: [(i32, usize); 3] = [(11, 5_000), (12, 9_000), (13, 20_000)];
const BACK: [(i32, usize); 2] = [(21, 4_800), (22, 7_000)];

/// `a`, `b` and `c` are 1, 2 and 3. The arrangement is a b a b c.
fn song() -> Vec<u8> {
    let mut members = BTreeMap::new();
    let mut sound = |value: i32, frames: usize| {
        let pcm = vec![value; frames * 2];
        let flac = scriptorium_flac::encode_stereo(&pcm, RATE, 16, 4096).unwrap();
        let (id, uri) = (format!("s{value}"), format!("audio/s{value}.flac"));
        let asset = json!({
            "assetId": id, "uri": uri, "codec": "flac", "firstSample": 0, "trimStartFrames": 0,
            "frameCount": frames, "sha256": sha256_hex(&flac), "chunkSha256": [],
        });
        members.insert(uri, flac);
        json!([{ "kind": "baked-audio", "busLayout": "stereo-master", "sampleRateHz": RATE, "assets": [asset] }])
    };
    let nodes: Vec<Value> = [("a", 1), ("b", 2), ("c", 3)]
        .into_iter()
        .map(|(id, value)| {
            // A passage that plays again while what follows has not arrived.
            let passage = (id == "a").then(|| json!({ "startTick": 240, "endTick": 720 }));
            json!({
                "id": id, "title": id, "safeLoopSpan": passage, "milliBpm": 120_000, "meter": { "numerator": 4, "denominator": 4 },
                "lengthTicks": 960, "realizations": sound(value, SCENE),
            })
        })
        .collect();
    let ways = [("a", "b", &THERE[..]), ("b", "a", &BACK[..])];
    let mut edges: Vec<Value> = Vec::new();
    for (from, to, sounds) in ways {
        for &(value, frames) in sounds {
            edges.push(json!({
                "id": format!("way-{value}"), "from": from, "to": to, "quantization": { "kind": "bar" },
                "overlapTicks": 96, "realizations": sound(value, frames),
            }));
        }
    }
    let work = json!({
        "protocolVersion": "1.0.0", "workId": "several", "title": "Several", "ticksPerQuarter": 960,
        "entryNode": "a", "nodes": nodes, "edges": edges, "defaultRoute": ["a", "b", "a", "b", "c"], "pact": {},
    });
    write_sasplay_archive(&serde_json::from_value(work).unwrap(), &members).unwrap()
}

fn arriving(bytes: &[u8]) -> (ArrivingSong, Loader<Vec<u8>>) {
    open_arriving_song(bytes.to_vec(), &PHONE).unwrap()
}

fn render(process: &mut MinstrelProcess, frames: usize) -> Vec<i32> {
    let mut all = Vec::with_capacity(frames);
    let mut out = [0.0; 256];
    while all.len() < frames {
        process.render_interleaved(128, 2, &mut out);
        all.extend(out.iter().step_by(2).map(|s| (s * 32_768.0) as i32));
    }
    all
}

/// The sounds as they come, with their frames.
fn parts(heard: &[i32]) -> Vec<(i32, usize)> {
    let same = heard.chunk_by(|a, b| a == b);
    same.map(|part| (part[0], part.len())).collect()
}

/// The numbers of the sounds between two scenes, as they come.
fn joins(heard: &[i32]) -> Vec<i32> {
    let parts = parts(heard);
    parts
        .iter()
        .map(|part| part.0)
        .filter(|n| *n > 10)
        .collect()
}

fn hear(song: &PlayableSong, seed: u64, frames: usize) -> Vec<i32> {
    let mut process = song.start_seeded(Ending::StartOver, Arc::default(), seed);
    render(&mut process, frames)
}

#[test]
fn another_sound_plays_each_time_and_plays_whole() {
    let song = open_song(&song()).unwrap();
    let mut firsts = BTreeSet::new();
    for seed in 0..20 {
        let heard = hear(&song, seed, 1_500_000);
        let parts = parts(&heard);
        // Without the last one, which the end of the recording cuts.
        for (at, &(value, frames)) in parts.iter().enumerate().rev().skip(1) {
            if let Some((_, whole)) = THERE.iter().chain(&BACK).find(|way| way.0 == value) {
                assert_eq!(frames, *whole, "{seed}: {value}");
                let (from, to) = if value < 20 { (1, 2) } else { (2, 1) };
                assert_eq!((parts[at - 1].0, parts[at + 1].0), (from, to));
            }
        }
        // Between the ways in and out of its two sides a scene plays what is left of it.
        assert!(parts.contains(&(2, SCENE - 2 * CUT)), "{parts:?}");
        for way in [&THERE[..], &BACK[..]] {
            let of = |value: &i32| way.iter().any(|way| way.0 == *value);
            // Both places of the arrangement where this way comes are in one list.
            let heard: Vec<i32> = joins(&heard).into_iter().filter(of).collect();
            assert!(heard.len() > 5);
            assert!(heard.windows(2).all(|two| two[0] != two[1]), "{heard:?}");
            firsts.insert(heard[0]);
        }
    }
    assert_eq!(firsts.len(), THERE.len() + BACK.len());
}

#[test]
fn every_way_to_open_the_song_plays_the_same() {
    let bytes = song();
    let whole = open_song(&bytes).unwrap();
    for seed in 0..12 {
        let mut expected = hear(&whole, seed, 600_000);
        let streaming = open_streaming_song(bytes.clone(), 64 * 1024).unwrap();
        let mut process = streaming.into_process_seeded(Ending::StartOver, Arc::default(), seed);
        assert!(
            render(&mut process, 600_000) == expected,
            "{seed}: streaming"
        );

        // It arrives about twice as fast as it plays.
        let (song, mut loader) = arriving(&bytes);
        (0..3).for_each(|_| assert!(loader.step().unwrap()));
        let mut process = song.start_seeded(Ending::StartOver, Arc::default(), seed);
        let mut heard = Vec::new();
        while heard.len() < 600_000 {
            heard.extend(render(&mut process, 2_048));
            loader.step().unwrap();
        }
        assert_eq!(
            song.waited(),
            0,
            "{seed}: the join that comes was not loaded first"
        );
        expected.truncate(heard.len());
        heard.truncate(expected.len());
        assert!(heard == expected, "{seed}: arriving");
    }
}

/// The loader takes the sound that will play, not another one of the same way.
#[test]
fn the_join_that_comes_arrives_before_the_others() {
    let bytes = song();
    for seed in 0..20 {
        let (song, mut loader) = arriving(&bytes);
        let mut process = song.start_seeded(Ending::StartOver, Arc::default(), seed);
        // This far it is the way in from silence, or `a`.
        render(&mut process, 128);
        if seed % 2 == 0 {
            (0..2).for_each(|_| assert!(loader.step().unwrap()));
            render(&mut process, 1_000);
        } else {
            // Nothing comes for long: from here on only what is there counts, not how fast the rest may come.
            render(&mut process, 1_000_000);
        }
        // The way in from silence, a, the longest way to b, and b: 1, 6, 5 and 6 blocks.
        (0..if seed % 2 == 0 { 16 } else { 18 }).for_each(|_| assert!(loader.step().unwrap()));
        let before = song.stood();
        // Into b, whichever way it goes there, and not to its end.
        let heard = render(&mut process, 43_000);
        assert_eq!(joins(&heard).len(), 1);
        assert_eq!(song.stood(), before, "{seed}");
        assert_eq!(song.repeated(), 0, "{seed}");
    }
}

#[test]
fn every_playing_draws_anew() {
    let song = open_song(&song()).unwrap();
    let first = |_| {
        let mut process = song.start(Ending::StartOver, Arc::default());
        joins(&render(&mut process, 30_000))[0]
    };
    assert_eq!((0..100).map(first).collect::<BTreeSet<_>>().len(), 3);
    let (arriving, mut loader) = arriving(&self::song());
    while loader.step().unwrap() {}
    let first = |_| {
        let mut process = arriving.start(Ending::StartOver, Arc::default());
        joins(&render(&mut process, 30_000))[0]
    };
    assert_eq!((0..100).map(first).collect::<BTreeSet<_>>().len(), 3);
}

#[test]
fn the_length_is_that_of_what_plays() {
    let song = open_song(&song()).unwrap();
    let mut lengths = BTreeSet::new();
    for seed in 0..20 {
        let controls: Arc<MinstrelControls> = Arc::default();
        let mut process = song.start_seeded(Ending::Stop, Arc::clone(&controls), seed);
        let frames = song.frames_seeded(seed) as usize;
        let heard = render(&mut process, frames + 48_000);
        let sounding = heard.iter().rposition(|s| *s != 0).unwrap();
        let ways: usize = (joins(&heard).iter())
            .map(|value| {
                THERE
                    .iter()
                    .chain(&BACK)
                    .find(|way| way.0 == *value)
                    .unwrap()
                    .1
            })
            .sum();
        // Silence after the song, and the ways in and out of silence, are the same for every seed.
        lengths.insert(frames - ways);
        assert!(sounding < frames);
    }
    assert_eq!(lengths.len(), 1);
    let first = THERE[0].1 * 2 + BACK[0].1;
    assert_eq!(song.frames() as usize, lengths.first().unwrap() + first);
}

/// A scene that is asked for comes through a sound of the way there, and what is heard agrees with what was said.
#[test]
fn a_scene_that_is_asked_for_comes_through_any_of_the_sounds() {
    let song = open_song(&song()).unwrap();
    let mut heard = BTreeSet::new();
    for seed in 0..30 {
        let controls: Arc<MinstrelControls> = Arc::default();
        let mut process = song.start_seeded(Ending::StartOver, Arc::clone(&controls), seed);
        render(&mut process, 1_000);
        // The second place of `b`.
        controls.request_theme(song.theme(3).unwrap());
        heard.insert(joins(&render(&mut process, 45_000))[0]);
        assert_eq!(controls.current_theme(), song.theme(3));
    }
    assert_eq!(heard.len(), 3);
}

#[test]
fn a_saved_playing_goes_on_with_the_same_sounds() {
    let song = open_song(&song()).unwrap();
    for at in [1_000, 23_000, 60_000, 130_000] {
        let mut process = song.start_seeded(Ending::StartOver, Arc::default(), 5);
        render(&mut process, at);
        let saved = process.save_state();
        let mut other = song.start_seeded(Ending::StartOver, Arc::default(), 6);
        other.load_state(&saved).unwrap();
        assert!(
            render(&mut other, 500_000) == render(&mut process, 500_000),
            "{at}"
        );
    }
}

/// `long-takes.sasplay` is a version 3 song as Signals & Sorcery Studio writes it, at 89 BPM: two sounds of four bars from
/// its first scene to its second, and two back. Each is longer than any transition of a plain song may be.
#[test]
fn four_bar_sounds_of_a_slow_song_take_turns_and_play_whole() {
    /// Four bars at 89 BPM, and the 506 frames in which the scene before it and the one after it fade.
    const WHOLE: usize = 517_753;
    let bytes = include_bytes!("long-takes.sasplay");
    let song = open_song(bytes).unwrap();
    for (from, to) in [(0, 1), (1, 0)] {
        let first = song.song().join(Some(from), Some(to)).unwrap();
        let others = song.song().alternates(Some(from), Some(to));
        assert_eq!(others.len(), 1);
        for join in [first, &others[0]] {
            assert!(join.clip.frames() >= WHOLE, "{}", join.clip.frames());
        }
    }
    let mut firsts = BTreeSet::new();
    for seed in 0..8 {
        // The song goes round through its third scene: the way from the first scene to the second comes four times.
        let heard = hear(&song, seed, 3_800_000);
        let long: Vec<(i32, usize)> = parts(&heard)
            .into_iter()
            .filter(|(value, frames)| (4001..=4002).contains(value) && *frames > 1)
            .collect();
        assert!(long.len() >= 4, "{seed}: {long:?}");
        assert!(
            long[..3].iter().all(|part| part.1 > WHOLE - 1_100),
            "{seed}: {long:?}"
        );
        assert!(
            long.windows(2).all(|two| two[0].0 != two[1].0),
            "{seed}: {long:?}"
        );
        firsts.insert(long[0].0);

        let streaming = open_streaming_song(bytes.to_vec(), 64 * 1024).unwrap();
        let mut process = streaming.into_process_seeded(Ending::StartOver, Arc::default(), seed);
        assert!(
            render(&mut process, 1_408_000) == heard[..1_408_000],
            "{seed}: streaming"
        );
    }
    assert_eq!(firsts.len(), 2);
}
