//! A scene without a prepared passage plays again as a whole when what follows it is late, and then the song goes on as if nothing
//! had happened.

#[allow(dead_code)]
mod one_scene;

use std::sync::Arc;

use minstrel_engine::song::{
    ArrivingSong, Ending, Loader, PHONE, PlayableSong, open_arriving_song, open_song,
};
use minstrel_engine::{MinstrelControls, MinstrelProcess, SceneCode};

/// Two seconds: one bar. Its end and its start are far apart.
const SCENE: usize = 96_000;
const FADE: usize = 480;

fn song() -> (Vec<u8>, Vec<f32>) {
    let sound = one_scene::ramp(SCENE);
    let heard = sound.iter().map(|s| *s as f32 / 32_768.0).collect();
    (one_scene::song(&sound, None, true), heard)
}

struct Late {
    song: ArrivingSong,
    loader: Loader<Vec<u8>>,
    process: MinstrelProcess,
    controls: Arc<MinstrelControls>,
    heard: Vec<f32>,
}

impl Late {
    /// The other scene is asked for, and nothing of it is here.
    fn new(bytes: &[u8]) -> Self {
        let (song, loader) = open_arriving_song(bytes.to_vec(), &PHONE).unwrap();
        let controls = Arc::<MinstrelControls>::default();
        let process = song.start_seeded(Ending::Stop, Arc::clone(&controls), 1);
        let late = Self {
            song,
            loader,
            process,
            controls,
            heard: Vec::new(),
        };
        late.controls.request_theme(late.song.theme(1).unwrap());
        late
    }

    fn with_its_scene(bytes: &[u8]) -> Self {
        let mut late = Self::new(bytes);
        while late.song.loaded().0 < SCENE as u64 {
            late.loader.step().unwrap();
        }
        late
    }

    fn arrive(&mut self) {
        while self.loader.step().unwrap() {}
    }

    fn play(&mut self, frames: usize, block: usize) {
        let to = self.heard.len() + frames * 2;
        while self.heard.len() < to {
            let mut out = vec![0.0; block.min((to - self.heard.len()) / 2) * 2];
            self.process.render_interleaved(out.len() / 2, 2, &mut out);
            self.heard.extend(out);
        }
    }

    /// Plays to the first frame that is not the song going on, and gives the song's frames until there.
    fn until_it_repeats(&mut self) -> usize {
        while !self.song.repeats() {
            assert!(self.heard.len() < SCENE * 4, "nothing repeats");
            self.play(1, 1);
        }
        self.heard.len() / 2 - 1
    }
}

fn whole(bytes: &[u8]) -> Vec<f32> {
    let song: PlayableSong = open_song(bytes).unwrap();
    let controls = Arc::<MinstrelControls>::default();
    let mut process = song.start_seeded(Ending::Stop, Arc::clone(&controls), 1);
    controls.request_theme(song.theme(1).unwrap());
    let mut heard = vec![0.0; SCENE * 8];
    process.render_interleaved(SCENE * 4, 2, &mut heard);
    heard
}

/// The largest step between two frames of one side.
fn step(heard: &[f32]) -> f32 {
    let steps = heard.windows(3).map(|three| (three[2] - three[0]).abs());
    steps.fold(0.0, f32::max)
}

#[test]
fn the_scene_plays_again_until_the_next_one_is_here_and_the_song_goes_on_at_the_very_next_frame() {
    let (bytes, scene) = song();
    let whole = whole(&bytes);
    let at = Late::with_its_scene(&bytes).until_it_repeats();
    for block in [1, 128, 1_234, 4_096] {
        let mut late = Late::with_its_scene(&bytes);
        late.play(at + SCENE + SCENE / 2, block);
        assert_eq!(late.song.repeated(), 2, "{block}");
        // It is here in the middle of the second time, which still plays to its end.
        late.arrive();
        late.play(SCENE * 2, block);
        assert_eq!((late.song.repeated(), late.song.repeats()), (2, false));
        assert_eq!(late.song.stood(), 2 * SCENE as u64, "{block}: whole bars");
        assert_eq!(late.song.waited(), 0, "{block}");

        let heard = &late.heard;
        assert!(heard[..at * 2] == whole[..at * 2], "{block}: before");
        let on = (at + 2 * SCENE) * 2;
        assert!(
            heard[on..] == whole[at * 2..][..heard.len() - on],
            "{block}: after"
        );
        // Each time: to the end of the scene, and from its start to the same place.
        // The song begins with this scene.
        let home = at;
        for time in 0..2 {
            let again = &heard[(at + time * SCENE) * 2..][..SCENE * 2];
            let (end, start) = again.split_at((SCENE - home) * 2);
            assert!(end == &scene[home * 2..], "{block}: to the end");
            assert!(
                start[FADE * 2..] == scene[FADE * 2..home * 2],
                "{block}: from the start"
            );
        }
        let (jump, own) = ((scene[0] - scene[SCENE * 2 - 2]).abs(), step(&scene));
        assert!(jump > 0.4, "the song would step by {jump}");
        let again = step(&heard[at * 2 - 2..on + 2]);
        assert!(
            again < own + 2.0 * jump / FADE as f32,
            "{block}: a step of {again}"
        );
    }
}

#[test]
fn a_song_whose_next_scene_is_here_repeats_nothing() {
    let (bytes, _) = song();
    let mut late = Late::new(&bytes);
    late.arrive();
    late.play(SCENE * 2, 128);
    assert_eq!((late.song.repeated(), late.song.stood()), (0, 0));
    assert!(late.heard == whole(&bytes)[..SCENE * 4]);
}

#[test]
fn a_request_that_needs_nothing_more_ends_the_repeat() {
    let (bytes, _) = song();
    let mut late = Late::with_its_scene(&bytes);
    late.until_it_repeats();
    late.play(1_000, 128);
    // Back to the scene that plays: it ends as it would have.
    late.controls.request_theme(late.song.theme(0).unwrap());
    late.play(128, 128);
    assert_eq!(
        late.controls.scene_report().code,
        SceneCode::ChangeCancelled
    );
    // That takes the song's short end, and nothing of the other scene.
    late.loader.step().unwrap();
    late.play(SCENE - 1_129, 128);
    assert!(late.song.repeats());
    late.play(128, 128);
    assert!(!late.song.repeats());
    late.play(SCENE, 128);
    assert_eq!((late.song.repeated(), late.song.waited()), (1, 0));
    assert!(late.song.loaded().0 < SCENE as u64 + 4_000);
}

#[test]
fn a_pause_in_a_repeat_changes_nothing_after_it() {
    let (bytes, _) = song();
    let whole = whole(&bytes);
    let mut late = Late::with_its_scene(&bytes);
    let at = late.until_it_repeats();
    late.play(10_000, 128);
    late.controls.set_paused(true);
    let stood = late.song.stood();
    late.heard.clear();
    late.play(48_000, 128);
    assert_eq!(late.song.stood(), stood);
    assert!(late.heard[2_000..].iter().all(|s| *s == 0.0));
    late.controls.set_paused(false);
    late.arrive();
    late.play(SCENE - stood as usize, 128);
    late.heard.clear();
    late.play(SCENE / 2, 128);
    assert!(late.heard == whole[at * 2..][..SCENE]);
}

#[test]
fn a_state_kept_in_a_repeat_goes_on_where_the_song_stood() {
    let (bytes, _) = song();
    let mut late = Late::with_its_scene(&bytes);
    let at = late.until_it_repeats();
    late.play(10_000, 128);
    let state = late.process.save_state();
    let mut other = Late::with_its_scene(&bytes);
    other.process.load_state(&state).unwrap();
    other.play(1_000, 128);
    assert!(other.song.repeats(), "the other scene is not here either");
    let mut other = Late::new(&bytes);
    other.arrive();
    other.process.load_state(&state).unwrap();
    other.play(SCENE / 2, 128);
    assert!(other.heard == whole(&bytes)[at * 2..][..SCENE]);
}

#[test]
fn a_scene_whose_start_is_not_here_is_not_repeated() {
    let (bytes, _) = song();
    let mut late = Late::new(&bytes);
    late.process.seek_frame(50_000);
    late.controls.request_theme(late.song.theme(1).unwrap());
    late.play(1, 1);
    while late.song.loaded().0 < SCENE as u64 - 50_000 + 2_000 {
        late.loader.step().unwrap();
    }
    late.play(SCENE, 128);
    assert_eq!(late.song.repeated(), 0);
    assert!(late.song.waited() > 0 && late.song.waits());
}

#[test]
fn a_jump_out_of_a_repeat_ends_it() {
    let (bytes, _) = song();
    let mut late = Late::with_its_scene(&bytes);
    late.until_it_repeats();
    late.process.seek_frame(1_000);
    late.play(128, 128);
    assert!(!late.song.repeats() && !late.song.waits());
}
