//! A song that plays while it arrives sounds as the same song opened whole, with silence where it had to wait.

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
fn it_waits_in_silence_and_goes_on_at_the_very_next_frame() {
    SONGS.into_iter().for_each(waits_and_goes_on);
}

fn waits_and_goes_on(bytes: &'static [u8]) {
    let whole = open_song(bytes).unwrap();
    let calls = 30_000;
    let mut reference = Offline::new(
        RATE,
        2,
        CALL as u32,
        Box::new(whole.start(Ending::StartOver, Arc::default())),
    );
    let expected = render(&mut reference, calls);

    let (song, mut loader) = arriving(bytes);
    let mut offline = Offline::new(
        RATE,
        2,
        CALL as u32,
        Box::new(song.start(Ending::StartOver, Arc::default())),
    );
    let mut played = Vec::new();
    let (mut waits, mut random) = (0, 7u32);
    for _ in 0..calls {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        // Half as fast as it is played.
        if random >> 26 == 0 {
            loader.step().unwrap();
        }
        let before = song.waited();
        let out = render(&mut offline, 1);
        let silent = (song.waited() - before) as usize;
        waits += usize::from(silent != 0);
        assert_eq!(song.waits(), silent != 0);
        let (sound, rest) = out.split_at((CALL - silent) * 2);
        assert!(rest.iter().all(|s| *s == 0.0));
        played.extend_from_slice(sound);
    }
    assert!(waits > 400, "it hardly waited: {waits}");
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
