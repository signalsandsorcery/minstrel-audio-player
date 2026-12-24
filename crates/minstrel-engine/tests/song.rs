//! A version 3 song from bytes to sound: `two-scenes.sasplay` is `play-large-two-scenes.sasplay` of the format's
//! conformance kit. What should be heard is put together here from the reader's steps, without the director.

mod listener;

use listener::Listener;
use minstrel_engine::song::{Ending, Limits, PHONE, PlayableSong, open_song, open_song_with};
use minstrel_engine::{SceneCode, StayCode};
use runepact_reader::Span;

const BYTES: &[u8] = include_bytes!("two-scenes.sasplay");

fn song() -> PlayableSong {
    open_song(BYTES).unwrap()
}

/// The song's own samples of a span.
fn samples(span: &Span) -> &[i16] {
    &span.clip.samples()[span.frames.start * 2..span.frames.end * 2]
}

/// Samples as the process puts them out.
fn output(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|s| f32::from(*s) / 32_768.0).collect()
}

/// The scenes `route` names, from silence, each through its own join. With `end`, the exit and the final silence too.
fn expected(playable: &PlayableSong, route: &[usize], after: Option<usize>, end: bool) -> Vec<i16> {
    let song = playable.song();
    let (mut heard, mut before) = (Vec::new(), None);
    for (at, &scene) in route.iter().enumerate() {
        let next = route.get(at + 1).copied().or(after);
        let step = song.step(before, scene, next).unwrap();
        heard.extend_from_slice(samples(&step.join));
        heard.extend_from_slice(samples(&step.scene));
        before = Some(scene);
    }
    if end {
        heard.extend_from_slice(song.join(before, None).unwrap().clip.samples());
        heard.extend(std::iter::repeat_n(0, song.final_silence_frames * 2));
    }
    heard
}

/// Which frame differs first is what a failure should say, not a million samples.
fn same(heard: &[f32], expected: &[i16]) {
    let expected = output(expected);
    assert!(heard.len() >= expected.len());
    let wrong = expected.iter().zip(heard).position(|(a, b)| a != b);
    assert_eq!(
        wrong.map(|sample| sample / 2),
        None,
        "the first wrong frame"
    );
}

#[test]
fn a_song_plays_whole_and_ends() {
    let song = song();
    let whole = expected(&song, &song.song().order, None, true);
    assert_eq!(song.frames(), whole.len() as u64 / 2);
    for block in [1, 64, 441, 4096] {
        let mut listener = Listener::new(&song, Ending::Stop, block);
        listener.hear_to(whole.len() / 2 - block);
        assert!(!listener.controls.is_finished());
        listener.hear_to(whole.len() / 2);
        assert!(listener.controls.is_finished());
        listener.hear_to(whole.len() / 2 + 9600);
        same(&listener.heard, &whole);
        assert!(listener.heard[whole.len()..].iter().all(|s| *s == 0.0));
    }
}

#[test]
fn a_song_that_starts_over_ends_when_asked() {
    let song = song();
    let mut listener = Listener::new(&song, Ending::StartOver, 256);
    let round = expected(&song, &[0, 1, 0, 1], Some(0), false);
    listener.hear_to(round.len() / 2 + 4800);
    same(&listener.heard, &round);
    listener.controls.request_finish();
    let whole = expected(&song, &[0, 1, 0, 1, 0], None, true);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
    assert!(listener.controls.is_finished());
}

#[test]
fn a_scene_asked_for_comes_through_its_own_join() {
    let song = song();
    let mut listener = Listener::new(&song, Ending::Stop, 128);
    let second = expected(&song, &[0], Some(1), false).len() / 2 + 4800;
    listener.hear_to(second);
    assert_eq!(listener.controls.current_theme(), song.theme(1));
    // The arrangement would end here; the listener goes back to the first scene.
    let first = song.theme_of_scene(0).unwrap();
    listener.controls.request_theme(first);
    listener.hear_to(second + 256);
    assert_eq!(listener.controls.scene_report().code, SceneCode::Queued);
    assert_eq!(listener.controls.pending_change(), Some(first));
    let whole = expected(&song, &[0, 1, 0, 1], None, true);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
}

#[test]
fn stay_repeats_the_artists_passage_once() {
    let song = song();
    let stay = song.song().stay.clone().unwrap();
    assert_eq!(stay.place, 0);
    let step = song.song().step(None, 0, Some(1)).unwrap();
    // The passage's end, on the song's clock.
    let end = step.join.frames.len() + stay.frames.end - step.scene.frames.start;
    let mut whole = expected(&song, &[0, 1], None, true);
    let passage = &song.song().scenes[0].clip.samples()[stay.frames.start * 2..stay.frames.end * 2];
    whole.splice(end * 2..end * 2, passage.iter().copied());

    let mut listener = Listener::new(&song, Ending::Stop, 128);
    listener.hear_to(4800);
    listener.controls.request_stay();
    listener.hear_to(9600);
    assert_eq!(listener.controls.stay_report().code, StayCode::Held);
    listener.hear_to(end + 4800);
    listener.controls.request_stay();
    listener.hear_to(end + 9600);
    assert_eq!(listener.controls.stay_report().code, StayCode::Spent);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
    assert!(listener.controls.is_finished());
}

#[test]
fn a_song_is_never_turned_up() {
    let song = song();
    let whole = expected(&song, &[0], Some(1), false);
    let mut listener = Listener::new(&song, Ending::Stop, 512);
    listener.controls.set_gain_db(12.0);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
}

#[test]
fn a_damaged_song_and_one_over_the_hosts_limits_are_refused() {
    let mut damaged = BYTES.to_vec();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 1;
    assert!(open_song(&damaged).is_err());
    let small = Limits {
        stored_bytes: BYTES.len() as u64 - 1,
        ..PHONE
    };
    assert!(open_song_with(BYTES, &PHONE).is_ok());
    let refusal = open_song_with(BYTES, &small).unwrap_err();
    assert_eq!(refusal.code.unwrap().as_str(), "SONG_OVER_PLAYER_LIMIT");
}
