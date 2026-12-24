//! Plays a `.sasplay` song. [`open_song`] is the one way every host gets a song: it hands over bytes and does no
//! parsing of its own. The format's own reader checks and decodes them, and Wayfinder's [`JoinDirector`] decides what
//! sounds at every frame. This module copies samples.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use runepact_reader::{Clip, Code, Edge, Song};
pub use runepact_reader::{Limits, RATE, Refusal};
use wayfinder::{
    BridgeId, DirectorAction, FrameJoin, JoinDirector, PlaceGraph, PlaceSpec, SegmentRef, Step,
    ThemeId,
};

use crate::{
    EngineMode, MinstrelControls, MinstrelProcess, STAY_NONE, STAY_REQUEST, SceneCode, StayCode,
};

/// A phone: 15 minutes of audio, 165 MiB decoded.
pub const PHONE: Limits = limits(64, 15);
/// A browser tab: 30 minutes of audio, 330 MiB decoded.
pub const WEB: Limits = limits(128, 30);
/// A computer: an hour of audio, 660 MiB decoded.
pub const DESKTOP: Limits = limits(512, 60);

/// No scene of the format, at 120 seconds, needs a member of 32 MiB.
const fn limits(stored_mib: u64, minutes: u64) -> Limits {
    Limits {
        stored_bytes: stored_mib << 20,
        member_bytes: 32 << 20,
        decoded_frames: minutes * 60 * RATE as u64,
        scenes: 15,
    }
}

/// The limits [`open_song`] uses on the platform this was built for.
pub const fn default_limits() -> Limits {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        PHONE
    } else if cfg!(target_family = "wasm") {
        WEB
    } else {
        DESKTOP
    }
}

/// The longest arrangement this player holds, in steps. The director's graph has a join for every pair of steps, so its
/// memory grows with the square of their number. 256 take a few megabytes. The format's own exporter writes 32 at most.
const MOST_STEPS: usize = 256;

/// What follows the last scene of the arrangement when nobody asks for anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The song's own exit and its final silence. Then it has ended.
    Stop,
    /// The first scene again, until [`MinstrelControls::request_finish`]. A song with no join from its last scene to
    /// its first ends as with [`Ending::Stop`].
    StartOver,
}

/// A checked, decoded song, ready to play as often as a host needs.
///
/// Every step of the arrangement is a *place* with an id of its own, so a scene that comes twice is two places. Scenes
/// that the arrangement leaves out come after them.
#[derive(Clone, Debug)]
pub struct PlayableSong {
    song: Arc<Song>,
    /// The scene of each place. A place's id is its position here.
    places: Vec<usize>,
    /// The audio of each join. A join's id is its position here.
    clips: Arc<[Clip]>,
    stop: PlaceGraph,
    start_over: PlaceGraph,
}

/// Reads and checks a whole song within the platform's [`default_limits`]. A refusal names the shared code every
/// reader gives.
///
/// The audio is decoded here, not while it plays, so call this off the audio thread and off the UI thread.
pub fn open_song(bytes: &[u8]) -> Result<PlayableSong, Refusal> {
    open_song_with(bytes, &default_limits())
}

/// [`open_song`] with a host's own limits.
pub fn open_song_with(bytes: &[u8], limits: &Limits) -> Result<PlayableSong, Refusal> {
    let song = runepact_reader::open_with(bytes, limits)?;
    let steps = song.order.len();
    if steps > MOST_STEPS {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "steps: this song has {steps} steps; this player plays songs of up to {MOST_STEPS}"
            ),
        });
    }
    let left_out = (0..song.scenes.len()).filter(|scene| !song.order.contains(scene));
    let places: Vec<usize> = song.order.iter().copied().chain(left_out).collect();
    playable(Arc::new(song), places, 0)
}

/// A song that begins at a place: its position in `places`.
fn playable(song: Arc<Song>, places: Vec<usize>, first: usize) -> Result<PlayableSong, Refusal> {
    let mut joins = Joins {
        song: &song,
        ids: BTreeMap::new(),
        clips: Vec::new(),
    };
    let stop = graph(&mut joins, &places, first, Ending::Stop)?;
    let start_over = graph(&mut joins, &places, first, Ending::StartOver)?;
    let clips = joins.clips.into();
    Ok(PlayableSong {
        song,
        places,
        clips,
        stop,
        start_over,
    })
}

/// The song's joins as the director takes them, each clip stored once.
struct Joins<'a> {
    song: &'a Song,
    ids: BTreeMap<(Edge, Edge), BridgeId>,
    clips: Vec<Clip>,
}

impl Joins<'_> {
    fn get(&mut self, from: Edge, to: Edge) -> Option<FrameJoin> {
        let join = self.song.join(from, to)?;
        let frames = join.clip.frames() as u64;
        let clip = (frames > 0).then(|| {
            let id = *self.ids.entry((from, to)).or_insert_with(|| {
                self.clips.push(join.clip.clone());
                BridgeId(self.clips.len() as u32 - 1)
            });
            (id, frames)
        });
        Some(FrameJoin {
            leave_frame: join.leave_at as u64,
            clip,
            enter_frame: join.enter_at as u64,
        })
    }
}

fn graph(
    joins: &mut Joins<'_>,
    places: &[usize],
    first: usize,
    ending: Ending,
) -> Result<PlaceGraph, Refusal> {
    let song = joins.song;
    let mut pairs = Vec::new();
    for (from, &leaves) in places.iter().enumerate() {
        for (to, &enters) in places.iter().enumerate() {
            if from != to
                && let Some(join) = joins.get(Some(leaves), Some(enters))
            {
                pairs.push((theme(from), theme(to), join));
            }
        }
    }
    let step = |place: usize| {
        let last = place + 1 == song.order.len();
        let to = match ending {
            // A scene that only a listener can ask for leads into the arrangement.
            _ if place >= song.order.len() => 0,
            Ending::Stop if last => return Step::End,
            Ending::StartOver if last && place == 0 => return Step::Loop,
            _ if last => 0,
            _ => place + 1,
        };
        let joined = pairs
            .iter()
            .any(|(from, into, _)| (*from, *into) == (theme(place), theme(to)));
        if joined {
            Step::To(theme(to))
        } else {
            Step::End
        }
    };
    let mut specs = Vec::new();
    for (place, &scene) in places.iter().enumerate() {
        let frames = song.scenes[scene].clip.frames() as u64;
        let stay = song.stay.as_ref().filter(|stay| stay.place == place);
        specs.push(PlaceSpec {
            id: theme(place),
            frames,
            // The format has a seam only for a scene that the arrangement joins to itself.
            seam: joins
                .get(Some(scene), Some(scene))
                .unwrap_or(FrameJoin::cut(frames, 0)),
            stay: stay.map(|stay| FrameJoin::cut(stay.frames.end as u64, stay.frames.start as u64)),
            end: joins.get(Some(scene), None),
            next: step(place),
        });
    }
    let entrance = joins.get(None, Some(places[first]));
    let silence = song.final_silence_frames as u64;
    PlaceGraph::new(theme(first), entrance, silence, specs, pairs).map_err(|error| Refusal {
        code: None,
        message: format!("the song's joins cannot be played: {error:?}"),
    })
}

fn theme(place: usize) -> ThemeId {
    ThemeId(place as u32)
}

impl PlayableSong {
    /// The song itself: names, order and audio.
    pub fn song(&self) -> &Song {
        &self.song
    }

    /// The scene of each place, as positions in [`Song::scenes`]: first the arrangement, then the scenes it leaves out.
    pub fn places(&self) -> &[usize] {
        &self.places
    }

    /// The id of a place, for [`MinstrelControls::request_theme`]. [`MinstrelControls::current_theme`] gives it back.
    pub fn theme(&self, place: usize) -> Option<ThemeId> {
        (place < self.places.len()).then(|| theme(place))
    }

    /// The first place of a scene.
    pub fn theme_of_scene(&self, scene: usize) -> Option<ThemeId> {
        let place = self.places.iter().position(|at| *at == scene)?;
        self.theme(place)
    }

    /// The same song, beginning at a place: with the entrance of its scene, and then on as the arrangement goes. For a
    /// listener who chooses a scene before the song plays. The audio is shared, so this is cheap, but it asks for memory:
    /// call it off the audio thread. `None` if there is no such place, or if its entrance leaves
    /// nothing of its scene to play.
    ///
    /// With [`Ending::StartOver`] what follows the last scene is the first of the arrangement, not this one.
    pub fn starting_at(&self, place: usize) -> Option<PlayableSong> {
        if place >= self.places.len() {
            return None;
        }
        playable(Arc::clone(&self.song), self.places.clone(), place).ok()
    }

    /// How many frames the song lasts with [`Ending::Stop`] when nobody asks for anything, its final silence included.
    pub fn frames(&self) -> u64 {
        let mut director = JoinDirector::new(self.stop.clone());
        let mut actions = Vec::new();
        while let Some(change) = director.next_change() {
            director.advance_to(change, &mut actions);
            actions.clear();
        }
        director.snapshot().end_frame.unwrap_or(0)
    }

    /// A process that plays from the start, listening to `controls`. The audio is shared, so a new one is cheap. It
    /// expects a stream at [`RATE`].
    pub fn start(&self, ending: Ending, controls: Arc<MinstrelControls>) -> MinstrelProcess {
        let graph = match ending {
            Ending::Stop => &self.stop,
            Ending::StartOver => &self.start_over,
        };
        let mut director = JoinDirector::new(graph.clone());
        // The artist's Stay repeats its passage once in a visit.
        director.set_stay_limit(1);
        let player = SongPlayer {
            song: Arc::clone(&self.song),
            scenes: self.places.clone(),
            clips: Arc::clone(&self.clips),
            director,
            actions: Vec::with_capacity(8),
            sounds: None,
            frame: 0,
        };
        MinstrelProcess::with_mode(EngineMode::Song(Box::new(player)), controls)
    }
}

/// Copies what the director names, frame by frame. Nothing is mixed: one segment sounds at a time.
pub(crate) struct SongPlayer {
    song: Arc<Song>,
    /// The scene of each place.
    scenes: Vec<usize>,
    clips: Arc<[Clip]>,
    director: JoinDirector,
    /// Room for the director's actions: at most four come back at once.
    actions: Vec<DirectorAction>,
    /// What sounds, and its next frame.
    sounds: Option<(SegmentRef, usize)>,
    /// The next frame to render, counted from the start of the song.
    frame: u64,
}

impl SongPlayer {
    /// Takes every change due at the frame that is rendered next.
    fn change(&mut self) {
        self.director.advance_to(self.frame, &mut self.actions);
        for action in self.actions.drain(..) {
            match action {
                DirectorAction::StartSegment {
                    segment,
                    source_offset_frames,
                    ..
                } => self.sounds = Some((segment, source_offset_frames as usize)),
                DirectorAction::StopSegment { .. } => self.sounds = None,
                _ => {}
            }
        }
    }

    pub(crate) fn render(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        controls: &MinstrelControls,
    ) {
        // What happens at this block's first frame is committed; from the next frame on, a request can change it.
        self.change();
        let now = self.frame;
        let asked = controls.pending_theme.swap(u32::MAX, Ordering::AcqRel);
        let mut scene = (asked != u32::MAX)
            .then(|| SceneCode::from_answer(self.director.request(ThemeId(asked), now)));
        if controls.finish.swap(false, Ordering::AcqRel) {
            scene = Some(SceneCode::from_answer(self.director.finish(now)));
        }
        // After the scene request, so that a Stay asked for in the same block takes it back.
        let stay = match controls.stay_command.swap(STAY_NONE, Ordering::AcqRel) {
            STAY_NONE => None,
            STAY_REQUEST => Some(StayCode::from_stay(self.director.stay(now))),
            _ => Some(StayCode::from_withdrawal(self.director.withdraw_stay(now))),
        };

        let mut done = 0;
        while done < left.len() {
            self.change();
            let change = self.director.next_change().unwrap_or(u64::MAX);
            let room = (left.len() - done) as u64;
            let count = room.min(change.saturating_sub(self.frame)).max(1) as usize;
            if let Some((segment, at)) = &mut self.sounds {
                let clip = match *segment {
                    SegmentRef::Theme(place) => {
                        &self.song.scenes[self.scenes[place.0 as usize]].clip
                    }
                    SegmentRef::Bridge(join) => &self.clips[join.0 as usize],
                };
                let frames = clip.samples()[*at * 2..(*at + count) * 2]
                    .as_chunks::<2>()
                    .0;
                let lanes = left[done..].iter_mut().zip(&mut right[done..]);
                for ((l, r), frame) in lanes.zip(frames) {
                    *l = f32::from(frame[0]) / 32_768.0;
                    *r = f32::from(frame[1]) / 32_768.0;
                }
                *at += count;
            }
            done += count;
            self.frame += count as u64;
        }

        let state = self.director.snapshot();
        controls.publish(
            stay,
            scene,
            Some(state.current_theme),
            state.pending_theme,
            state.held_boundary.is_some(),
        );
        if state.end_frame.is_some_and(|end| self.frame >= end) {
            controls.finished.store(true, Ordering::Release);
        }
    }
}
