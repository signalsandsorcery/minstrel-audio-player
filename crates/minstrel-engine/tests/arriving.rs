//! A song that plays while it arrives sounds as the same song opened whole, with silence or a repeat where it had to wait.

use std::cell::Cell;
use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::song::{
    ArrivingSong, Ending, Loader, PHONE, RATE, ReadAt, ReadAtError, open_arriving_song, open_song,
    open_streaming_song,
};
use minstrel_engine::{MinstrelControls, MinstrelProcess};

/// A song of format 3, and one of Runepact 1.0, whose joins are fades that the player makes itself.
const SONGS: [&[u8]; 2] = [
    include_bytes!("two-scenes.sasplay"),
    include_bytes!("two-scenes-v1.sasplay"),
];
const CALL: usize = 128;

/// The song's bytes, on a line that can be cut.
struct Line {
    song: &'static [u8],
    cut: Cell<bool>,
}

impl ReadAt for Line {
    fn len(&self) -> u64 {
        self.song.len() as u64
    }

    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> Result<(), ReadAtError> {
        if self.cut.get() {
            return Err(ReadAtError::Io(std::io::ErrorKind::ConnectionReset));
        }
        self.song.read_exact_at(offset, out)
    }
}

fn arriving(song: &'static [u8]) -> (ArrivingSong, Loader<Line>) {
    let cut = Cell::new(false);
    open_arriving_song(Line { song, cut }, &PHONE).unwrap()
}

fn render(offline: &mut Offline, calls: usize) -> Vec<f32> {
    let mut out = vec![0.0; calls * CALL * 2];
    out.chunks_mut(CALL * 2)
        .for_each(|call| offline.render(call));
    out
}

/// Plays with requests at fixed calls.
fn listen(
    offline: &mut Offline,
    controls: &MinstrelControls,
    asks: [wayfinder::ThemeId; 2],
) -> Vec<f32> {
    let mut out = Vec::new();
    for call in 0..30_000 {
        match call {
            700 | 9_000 => controls.request_theme(asks[1]),
            1_500 | 15_000 => controls.request_stay(),
            1_900 => controls.withdraw_stay(),
            5_000 => controls.request_theme(asks[0]),
            26_000 => controls.request_finish(),
            _ => {}
        }
        out.extend(render(offline, 1));
    }
    out
}

#[test]
fn a_song_that_has_arrived_sounds_as_one_opened_whole() {
    SONGS.into_iter().for_each(arrives_whole);
}

fn arrives_whole(bytes: &'static [u8]) {
    let whole = open_song(bytes).unwrap();
    let (song, mut loader) = arriving(bytes);
    assert_eq!(song.loaded().0, 0);
    while loader.step().unwrap() {}
    assert_eq!(song.loaded().0, song.loaded().1);
    assert_eq!(song.places(), whole.places());
    assert_eq!(song.order(), whole.song().order);
    let names = whole
        .song()
        .scenes
        .iter()
        .map(|s| (s.id.clone(), s.name.clone()));
    assert_eq!(song.scenes(), names.collect::<Vec<_>>());
    for (i, scene) in whole.song().scenes.iter().enumerate() {
        assert_eq!(song.bpm(i), scene.bpm);
        assert_eq!(song.energy(i), scene.energy());
    }
    assert!(song.bpm(0).is_some());
    assert_eq!(song.bpm(whole.song().scenes.len()), None);

    let asks = [
        whole.theme_of_scene(0).unwrap(),
        whole.theme_of_scene(1).unwrap(),
    ];
    let [one, other] = [Arc::default(), Arc::default()];
    let mut expected = Offline::new(
        RATE,
        2,
        CALL as u32,
        Box::new(whole.start(Ending::StartOver, Arc::clone(&one))),
    );
    let mut got = Offline::new(
        RATE,
        2,
        CALL as u32,
        Box::new(song.start(Ending::StartOver, Arc::clone(&other))),
    );
    let expected = listen(&mut expected, &one, asks);
    assert!(expected.iter().any(|s| *s != 0.0));
    assert!(expected == listen(&mut got, &other, asks));
    assert_eq!(song.waited(), 0);
}

#[test]
fn it_waits_and_goes_on_at_the_very_next_frame() {
    SONGS.into_iter().for_each(waits_and_goes_on);
}

fn waits_and_goes_on(bytes: &'static [u8]) {
    let whole = open_song(bytes).unwrap();
    // Behind the passage that could play again.
    let (frames, stay) = (6_000 * CALL, whole.song().stay.clone());
    let from = stay.map_or(0, |stay| stay.frames.end as u64 + 2_000);
    let mut process = whole.start(Ending::StartOver, Arc::default());
    process.seek_frame(from);
    let mut expected = vec![0.0; frames * 2];
    process.render_interleaved(frames, 2, &mut expected);

    let (song, mut loader) = arriving(bytes);
    let mut process = song.start(Ending::StartOver, Arc::default());
    process.seek_frame(from);
    let mut played = Vec::new();
    let mut random = 7u32;
    for _ in 0..frames {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        // Half as fast as it is played.
        if random >> 19 == 0 {
            loader.step().unwrap();
        }
        let (waited, stood) = (song.waited(), song.stood());
        let mut out = [0.0; 2];
        process.render_interleaved(1, 2, &mut out);
        let silent = song.waited() != waited;
        assert_eq!(song.waits(), silent);
        if silent {
            assert_eq!(out, [0.0; 2]);
        }
        // What plays again is not the song going on.
        if song.stood() == stood {
            played.extend_from_slice(&out);
        }
    }
    assert!(
        song.waited() > 20_000,
        "it hardly waited: {}",
        song.waited()
    );
    assert!(played.len() > 48_000, "it hardly played");
    assert!(played == expected[..played.len()]);
}

#[test]
fn the_sound_arrives_in_the_order_in_which_it_is_played() {
    SONGS.into_iter().for_each(arrives_in_order);
}

fn arrives_in_order(bytes: &'static [u8]) {
    let (song, mut loader) = arriving(bytes);
    let controls = Arc::<MinstrelControls>::default();
    let mut offline = Offline::new(
        RATE,
        2,
        CALL as u32,
        Box::new(song.start(Ending::StartOver, Arc::clone(&controls))),
    );
    // A little faster than it is played is enough when nobody asks: the last block of a sound is a short one.
    loader.step().unwrap();
    for call in 0..30_000 {
        if call % 24 == 0 {
            loader.step().unwrap();
        }
        render(&mut offline, 1);
    }
    assert_eq!(song.waited(), 0);
}

#[test]
fn a_line_that_is_cut_loses_nothing_once_it_is_back() {
    SONGS.into_iter().for_each(survives_a_cut);
}

fn survives_a_cut(bytes: &'static [u8]) {
    let (song, mut loader) = arriving(bytes);
    for _ in 0..5 {
        loader.step().unwrap();
    }
    loader.source().cut.set(true);
    // What the reader has in hand it still gives.
    while let Ok(true) = loader.step() {}
    let had = song.loaded();
    assert!(had.0 < had.1);
    assert!(loader.step().is_err());
    assert_eq!(song.loaded(), had);
    loader.source().cut.set(false);
    while loader.step().unwrap() {}
    assert_eq!(song.loaded().0, had.1);
}

#[test]
fn a_song_that_is_streamed_from_a_file_sounds_as_one_opened_whole() {
    for bytes in SONGS {
        let whole = open_song(bytes).unwrap();
        let asks = [0, 1].map(|scene| whole.theme_of_scene(scene).unwrap());
        let heard = |process: MinstrelProcess, controls: &MinstrelControls| {
            let mut offline = Offline::new(RATE, 2, CALL as u32, Box::new(process));
            listen(&mut offline, controls, asks)
        };
        let [one, other] = [Arc::default(), Arc::default()];
        let expected = heard(whole.start(Ending::StartOver, Arc::clone(&one)), &one);
        assert!(expected.iter().any(|s| *s != 0.0));
        let song = open_streaming_song(bytes, 0).unwrap();
        let streamed = song.into_process(Ending::StartOver, Arc::clone(&other));
        assert!(heard(streamed, &other) == expected);
    }
}

/// Where the first scene's prepared passage begins and ends in the song, and the whole song, played to its end.
fn passage() -> (usize, usize, Vec<f32>) {
    let whole = open_song(SONGS[0]).unwrap();
    let stay = whole.song().stay.clone().unwrap();
    let mut process = whole.start(Ending::Stop, Arc::default());
    let mut out = vec![0.0; 900_000 * 2];
    process.render_interleaved(900_000, 2, &mut out);
    // The entrance plays over the start of the scene.
    let scene = whole.song().scenes[0].clip.samples();
    let region = &scene[stay.frames.start * 2..stay.frames.end * 2];
    let at = |f: usize| {
        out[f * 2..]
            .iter()
            .zip(region)
            .take(4_000)
            .all(|(a, b)| *a == f32::from(*b) / 32_768.0)
    };
    let start = (stay.frames.start - 1_000..stay.frames.start + 1_000)
        .find(|f| at(*f))
        .unwrap();
    (start, start + stay.frames.len(), out)
}

/// The prepared passage of the first scene plays again until the join and the next scene are there, each time to its end.
#[test]
fn the_prepared_passage_plays_again_until_what_follows_is_here() {
    let (start, end, whole) = passage();
    let cut = |from: usize, to: usize| &whole[from * 2..to * 2];
    for (frames, asks) in [(128, false), (1_234, false), (128, true)] {
        let (song, mut loader) = arriving(SONGS[0]);
        let controls = Arc::<MinstrelControls>::default();
        let mut process = song.start(Ending::Stop, Arc::clone(&controls));
        // The first scene is here, and not all of the second.
        while song.loaded().0 < 384_000 + 100_000 {
            loader.step().unwrap();
        }
        let mut heard = Vec::new();
        let mut buffer = vec![0.0; frames * 2];
        // To the middle of the second time.
        let middle = end + (end - start) + (end - start) / 2;
        while heard.len() < middle * 2 {
            process.render_interleaved(frames, 2, &mut buffer);
            heard.extend_from_slice(&buffer);
            assert_eq!(song.repeats(), song.repeated() > 0);
            // A Stay is the listener's own, and comes on top.
            if asks && heard.len() / 2 / frames == 800 {
                controls.request_stay();
            }
        }
        assert_eq!(song.repeated(), if asks { 1 } else { 2 });
        // It arrives in the middle, and the passage still plays to its end.
        while loader.step().unwrap() {}
        while heard.len() < whole.len() {
            process.render_interleaved(frames, 2, &mut buffer);
            heard.extend_from_slice(&buffer);
        }
        let mut expected = cut(0, end).to_vec();
        expected.extend_from_slice(cut(start, end));
        expected.extend_from_slice(cut(start, end));
        expected.extend_from_slice(cut(end, whole.len() / 2));
        assert!(
            heard[..whole.len()] == expected[..whole.len()],
            "{frames} {asks}"
        );
        assert_eq!((song.waited(), song.repeats()), (0, false));
        assert_eq!(song.stood(), song.repeated() * (end - start) as u64);
        assert_eq!(song.repeated(), if asks { 1 } else { 2 });
    }
}

#[test]
fn a_song_that_arrives_in_time_repeats_nothing() {
    let (_, _, whole) = passage();
    let (song, mut loader) = arriving(SONGS[0]);
    let mut process = song.start(Ending::Stop, Arc::default());
    let mut heard = vec![0.0; whole.len()];
    for call in heard.chunks_mut(CALL * 2) {
        // Far faster than it is played.
        loader.step().unwrap();
        process.render_interleaved(call.len() / 2, 2, call);
    }
    assert_eq!((song.repeated(), song.waited()), (0, 0));
    assert!(heard == whole);
}

/// Plays the song to its end over a line that gives `per_second(t)` blocks at second `t`. Gives the song and, for the first
/// time it went on after a repeat, whether all of it was there.
fn over(per_second: impl Fn(f64) -> f64) -> (ArrivingSong, Option<bool>) {
    let (song, mut loader) = arriving(SONGS[0]);
    (0..6).for_each(|_| assert!(loader.step().unwrap()));
    let mut process = song.start(Ending::Stop, Arc::default());
    let (mut due, mut went_on) = (1.0, None);
    let mut buffer = [0.0; CALL * 2];
    for call in 0..30 * RATE as usize / CALL {
        let second = CALL as f64 / f64::from(RATE);
        due += per_second(call as f64 * second) * second;
        while due >= 1.0 {
            loader.step().unwrap();
            due -= 1.0;
        }
        let repeating = song.repeats();
        process.render_interleaved(CALL, 2, &mut buffer);
        if repeating && !song.repeats() && went_on.is_none() {
            went_on = Some(song.loaded().0 == song.loaded().1);
        }
    }
    (song, went_on)
}

/// Blocks in a second when a song comes as fast as it is played.
const AS_PLAYED: f64 = RATE as f64 / 4096.0;

#[test]
fn a_slow_song_goes_on_as_soon_as_the_rest_will_come_in_time() {
    // The passage ends after 4 seconds. The line is fast at first, and slower than playback from then on.
    let slow = |times: f64| move |t: f64| AS_PLAYED * if t < 1.5 { 4.0 } else { times };
    for times in [0.5, 0.7] {
        let (song, went_on) = over(slow(times));
        assert_eq!(song.waited(), 0, "{times}");
        assert!(song.repeated() > 0, "{times}");
        assert_eq!(went_on, Some(false), "{times}: it waited for all of it");
    }
    // What came early makes up for this one.
    let (song, _) = over(slow(0.85));
    assert_eq!((song.waited(), song.repeated()), (0, 0));
}

#[test]
fn a_song_that_was_fast_and_comes_no_more_is_not_trusted() {
    let (song, went_on) = over(|t| if t < 1.5 { AS_PLAYED * 4.0 } else { 0.0 });
    assert_eq!((song.waited(), went_on), (0, None));
    assert!(song.repeats());
}
