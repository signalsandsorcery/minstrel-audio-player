//! A song of one scene plays while it arrives. How the scene meets itself depends on all of it, so that is found on the way:
//! what sounds is still the song opened whole, and where it is not found in time there is silence.

mod one_scene;

use std::cell::Cell;
use std::sync::Arc;

use minstrel_engine::song::{
    ArrivingSong, Ending, Loader, PHONE, ReadAt, ReadAtError, open_arriving_song, open_song,
};
use minstrel_engine::{MinstrelControls, MinstrelProcess};
use one_scene::{noise, ramp, song};

const FRAMES: usize = 60_000;

/// The song's bytes, and how many of them were read.
struct Counted(Vec<u8>, Cell<usize>);

impl ReadAt for Counted {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> Result<(), ReadAtError> {
        self.1.set(self.1.get() + out.len());
        self.0.read_exact_at(offset, out)
    }
}

fn arriving(bytes: &[u8]) -> (ArrivingSong, Loader<Counted>) {
    open_arriving_song(Counted(bytes.to_vec(), Cell::new(0)), &PHONE).unwrap()
}

fn render(process: &mut MinstrelProcess, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    process.render_interleaved(frames, 2, &mut out);
    out
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }
}

#[test]
fn whatever_is_asked_and_however_it_arrives_it_is_the_song_opened_whole() {
    let songs = [
        (ramp(FRAMES), true),
        (ramp(FRAMES), false),
        (noise(FRAMES), true),
        (noise(FRAMES), false),
        (ramp(960), false),
        (ramp(900), false),
        (ramp(4_096 * 3 + 100), true),
    ]
    .map(|(sound, beside)| song(&sound, None, beside));
    let (mut stood, mut repeated, mut answers, mut jumps) = (0, 0, 0, 0);
    for seed in 0..150 {
        let mut dice = Dice(seed);
        let bytes = &songs[seed as usize % songs.len()];
        let ending = [Ending::StartOver, Ending::StartOver, Ending::Stop][dice.roll(3) as usize];
        let whole = open_song(bytes).unwrap();
        let (song, mut loader) = arriving(bytes);
        let [one, other]: [Arc<MinstrelControls>; 2] = Default::default();
        let mut expected = whole.start(ending, Arc::clone(&one));
        let mut got = song.start(ending, Arc::clone(&other));
        // One block of the loader in so many frames: from half as fast as it is played to ten times as fast.
        let every = 400 + dice.roll(8_000);
        let (mut due, mut asked, mut jumped) = (0, false, false);
        let mut heard = 0;
        while heard < 200_000 {
            let frames = 1 + dice.roll(1_500) as usize;
            due += frames as u64;
            while due >= every {
                loader.step().unwrap();
                due -= every;
            }
            // One thing at a time, until the song opened whole has answered as well.
            if !asked && dice.roll(12) == 0 {
                asked = true;
                answers += 1;
                let what = dice.roll(6);
                let place = dice.roll(whole.places().len() as u64) as usize;
                for controls in [&one, &other] {
                    match what {
                        0 | 1 => controls.request_theme(whole.theme(place).unwrap()),
                        2 | 3 => controls.request_stay(),
                        4 => controls.withdraw_stay(),
                        _ if heard > 150_000 => controls.request_finish(),
                        _ => {}
                    }
                }
            } else if !asked && dice.roll(150) == 0 {
                jumps += 1;
                jumped = true;
                let to = dice.roll(200_000);
                expected.seek_frame(to);
                got.seek_frame(to);
            }
            let (waited, before, repeating) = (song.waited(), song.stood(), song.repeats());
            let jumped = std::mem::take(&mut jumped);
            let out = render(&mut got, frames);
            let silent = (song.waited() - waited) as usize;
            // The scene played again: not the song going on, at the start of these frames or at their end.
            let again = (song.stood() - before) as usize - silent;
            stood += usize::from(silent > 0);
            assert_eq!(song.waits(), silent > 0);
            let (sound, rest) = out.split_at((frames - silent) * 2);
            assert!(rest.iter().all(|s| *s == 0.0));
            let own = frames - silent - again;
            let sound = if repeating && !jumped {
                &sound[again * 2..]
            } else {
                &sound[..own * 2]
            };
            if own > 0 {
                let as_ever = render(&mut expected, own);
                assert!(as_ever == sound, "{seed} at {heard}");
                asked = false;
            }
            // Where it stands still it has already taken what the other takes with the next frame.
            if silent + again == 0 {
                assert_eq!(one.current_theme(), other.current_theme(), "{seed}");
                assert_eq!(one.pending_change(), other.pending_change(), "{seed}");
                assert_eq!(one.is_finished(), other.is_finished(), "{seed}");
            }
            heard += frames;
        }
        repeated += song.repeated();
        while loader.step().unwrap() {}
        assert_eq!(song.loaded().0, song.loaded().1);
    }
    assert!(
        stood > 1_000 && repeated > 5 && answers > 1_000 && jumps > 50,
        "{stood} {repeated} {answers} {jumps}"
    );
}

#[test]
fn it_opens_without_its_sound_and_begins_with_the_first_of_it() {
    let bytes = song(&noise(FRAMES * 10), None, false);
    let (song, mut loader) = arriving(&bytes);
    assert!(bytes.len() > 1_000_000);
    assert!(loader.source().1.get() < 64 * 1024);
    assert_eq!(song.loaded().0, 0);
    // The fade that it begins with, and a piece of the scene.
    (0..2).for_each(|_| assert!(loader.step().unwrap()));
    let mut process = song.start(Ending::StartOver, Arc::default());
    assert!(render(&mut process, 4_096).iter().any(|s| *s != 0.0));
    assert_eq!(song.waited(), 0);
}

/// Everything but the last piece is there: it plays to where a fade would begin and stands still, with what was asked there kept
/// until the song goes on.
#[test]
fn it_stands_still_where_it_may_fade_until_it_knows() {
    for sound in [ramp(FRAMES), noise(FRAMES)] {
        let bytes = song(&sound, None, true);
        let whole = open_song(&bytes).unwrap();
        let (song, mut loader) = arriving(&bytes);
        let blocks = FRAMES.div_ceil(4_096);
        // The fade that it begins with is a piece as well.
        (0..blocks).for_each(|_| assert!(loader.step().unwrap()));
        let [one, other]: [Arc<MinstrelControls>; 2] = Default::default();
        let mut expected = whole.start(Ending::StartOver, Arc::clone(&one));
        let mut got = song.start(Ending::StartOver, Arc::clone(&other));
        // The last piece begins before the fade would; this plays up to it.
        let before = (blocks - 1) * 4_096;
        assert!(before < FRAMES - 480);
        assert!(render(&mut got, before) == render(&mut expected, before));
        assert!(render(&mut got, 5_000).iter().all(|s| *s == 0.0));
        assert_eq!((song.waited(), song.waits()), (5_000, true));
        loader.step().unwrap();
        assert!(render(&mut got, 90_000) == render(&mut expected, 90_000));
        assert_eq!(song.waited(), 5_000);
    }
}

/// To the last frame before the first fade would begin, into it, to its end, and into later ones. Whether those are fades is
/// not known yet when the song is asked to jump.
#[test]
fn a_jump_over_what_is_not_known_waits_and_lands_where_it_should() {
    for sound in [ramp(FRAMES), noise(FRAMES)] {
        let bytes = song(&sound, None, true);
        let whole = open_song(&bytes).unwrap();
        for to in [
            59_519, 59_520, 59_700, 60_000, 60_100, 119_040, 119_300, 119_900, 700_000,
        ] {
            let [one, other]: [Arc<MinstrelControls>; 2] = Default::default();
            let mut expected = whole.start(Ending::StartOver, Arc::clone(&one));
            expected.seek_frame(to);
            let (song, mut loader) = arriving(&bytes);
            let mut got = song.start(Ending::StartOver, Arc::clone(&other));
            got.seek_frame(to);
            (0..3).for_each(|_| assert!(loader.step().unwrap()));
            assert!(render(&mut got, 700).iter().all(|s| *s == 0.0), "{to}");
            // What is asked now is answered when the song goes on.
            for controls in [&one, &other] {
                controls.request_theme(whole.theme(1).unwrap());
            }
            assert!(render(&mut got, 700).iter().all(|s| *s == 0.0), "{to}");
            while loader.step().unwrap() {}
            let (got, expected) = (render(&mut got, 90_000), render(&mut expected, 90_000));
            assert!(got == expected, "{to}");
        }
    }
}

/// A passage that the artist has prepared plays again until the rest of the scene is there, and nothing is silent.
#[test]
fn its_prepared_passage_plays_again_until_all_of_it_is_here() {
    for sound in [ramp(FRAMES * 4), noise(FRAMES * 4)] {
        // From frame 20,000 to 100,000 of 240,000.
        let bytes = song(&sound, Some([800, 4_000]), false);
        let whole = open_song(&bytes).unwrap();
        assert_eq!(whole.song().stay.as_ref().unwrap().frames, 20_000..100_000);
        let (song, mut loader) = arriving(&bytes);
        while song.loaded().0 < 200_000 {
            loader.step().unwrap();
        }
        let mut got = song.start(Ending::StartOver, Arc::default());
        let first = render(&mut got, 100_000);
        let again = render(&mut got, 80_000);
        assert!(again == first[20_000 * 2..]);
        assert!(song.repeats() && !song.waits());
        while loader.step().unwrap() {}
        let again = render(&mut got, 80_000);
        assert!(again != first[20_000 * 2..], "it went on at once");
        let mut expected = whole.start(Ending::StartOver, Arc::default());
        assert!(render(&mut expected, 100_000) == first);
        assert!(render(&mut expected, 80_000) == again);
        assert!(render(&mut expected, 300_000) == render(&mut got, 300_000));
        assert_eq!((song.waited(), song.repeated()), (0, 1));
    }
}

#[test]
fn a_state_goes_on_at_the_next_frame() {
    for sound in [ramp(FRAMES), noise(FRAMES)] {
        let whole = open_song(&song(&sound, None, false)).unwrap();
        for at in [100, 1_000, 59_519, 59_520, 59_900, 60_000, 60_100, 130_000] {
            let mut expected = whole.start(Ending::StartOver, Arc::default());
            render(&mut expected, at);
            let mut got = whole.start(Ending::StartOver, Arc::default());
            got.load_state(&expected.save_state()).unwrap();
            let (got, expected) = (render(&mut got, 90_000), render(&mut expected, 90_000));
            assert!(got == expected, "{at}");
        }
    }
}

/// A damaged state is refused, or plays something, and nothing breaks.
#[test]
fn a_state_whose_frame_is_wrong_breaks_nothing() {
    let whole = open_song(&song(&ramp(FRAMES), None, false)).unwrap();
    for at in [100, 1_000, 59_700, 60_500] {
        let mut process = whole.start(Ending::StartOver, Arc::default());
        render(&mut process, at);
        let state = process.save_state();
        let field = |state: &[u8]| {
            let wanted = (at as u64).to_le_bytes();
            state.windows(8).position(|bytes| bytes == wanted).unwrap()
        };
        let place = field(&state);
        for (frame, taken) in [
            (0, at == 100), // within its first block
            (at as u64 + 40_000, true),
            (at as u64 + 100_000, false),
            (u64::MAX, false),
        ] {
            let mut state = state.clone();
            state[place..place + 8].copy_from_slice(&frame.to_le_bytes());
            let mut process = whole.start(Ending::StartOver, Arc::default());
            assert_eq!(process.load_state(&state).is_ok(), taken, "{at} {frame}");
            render(&mut process, 130_000);
        }
    }
}

/// The state of a song at each point, put into one that has just begun to arrive.
#[test]
fn a_state_can_be_put_into_a_song_that_has_not_arrived() {
    for sound in [ramp(FRAMES), noise(FRAMES)] {
        let bytes = song(&sound, None, false);
        let whole = open_song(&bytes).unwrap();
        for at in [
            1_000, 59_519, 59_520, 59_900, 59_999, 60_000, 60_100, 130_000,
        ] {
            let mut expected = whole.start(Ending::StartOver, Arc::default());
            render(&mut expected, at);
            let state = expected.save_state();
            let (song, mut loader) = arriving(&bytes);
            let mut got = song.start(Ending::StartOver, Arc::default());
            got.load_state(&state).unwrap();
            assert!(render(&mut got, 300).iter().all(|s| *s == 0.0), "{at}");
            while loader.step().unwrap() {}
            let (got, expected) = (render(&mut got, 150_000), render(&mut expected, 150_000));
            let first = (got.iter().zip(&expected)).position(|(a, b)| a != b);
            assert_eq!(first.map(|f| (f, got[f], expected[f])), None, "{at}");
        }
    }
}
