//! Plays a `.sasplay` song. [`open_song`] is the one way every host gets a song: it hands over bytes and does no
//! parsing of its own. The format's own reader checks and decodes them, and Wayfinder's [`JoinDirector`] decides what
//! sounds at every frame. This module copies samples.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub use runepact_reader::{CallbackReadAt, Limits, RATE, ReadAt, ReadAtError, Refusal};
use runepact_reader::{Clip, Code, Edge, Song, StreamingSong};
use wayfinder::{
    BridgeId, DirectorAction, FrameJoin, JoinDirector, JoinDirectorState, PlaceGraph, PlaceSpec,
    SegmentRef, Step, ThemeId,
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

/// Default bounded-RAM LRU decoded-block cache budget for [`open_streaming_song`] (4 MiB).
pub const DEFAULT_STREAM_CACHE_BYTES: usize = 4 * 1024 * 1024;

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
            backing: SongBacking::Resident {
                song: Arc::clone(&self.song),
                clips: Arc::clone(&self.clips),
            },
            scenes: self.places.clone(),
            director,
            actions: Vec::with_capacity(8),
            sounds: None,
            frame: 0,
        };
        MinstrelProcess::with_mode(EngineMode::Song(Box::new(player)), controls)
    }
}

/// A checked `.sasplay` song opened for bounded-RAM VFS/pak streaming via [`open_streaming_song`].
#[derive(Debug)]
pub struct StreamingPlayableSong<R: ReadAt> {
    reader: StreamingSong<R>,
    places: Vec<usize>,
    join_edges: Arc<[(Edge, Edge)]>,
    stop: PlaceGraph,
    start_over: PlaceGraph,
}

/// Opens and validates a `.sasplay` song from any random-access [`ReadAt`] source (file, pak archive, or VFS callback)
/// without loading full audio members into memory. Decoded blocks are cached up to `cache_budget_bytes`
/// (`0` selects [`DEFAULT_STREAM_CACHE_BYTES`]).
pub fn open_streaming_song<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
) -> Result<StreamingPlayableSong<R>, Refusal> {
    open_streaming_song_with(source, cache_budget_bytes, &default_limits())
}

/// [`open_streaming_song`] with custom player [`Limits`].
pub fn open_streaming_song_with<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
) -> Result<StreamingPlayableSong<R>, Refusal> {
    open_streaming_impl(source, cache_budget_bytes, limits, false)
}

/// Opens a song that is still arriving: its directory and manifest are read and checked now, and each piece of its sound when
/// playback comes to it. Rendering then waits for `source`, so render ahead on a thread of your own, never in an audio
/// callback. A piece that `source` cannot give, or that is damaged, sounds as silence: ask your source after each block
/// whether it is still well, and stop if it is not.
pub fn open_arriving_song_with<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
) -> Result<StreamingPlayableSong<R>, Refusal> {
    open_streaming_impl(source, cache_budget_bytes, limits, true)
}

fn open_streaming_impl<R: ReadAt>(
    source: R,
    cache_budget_bytes: usize,
    limits: &Limits,
    arriving: bool,
) -> Result<StreamingPlayableSong<R>, Refusal> {
    let budget = if cache_budget_bytes == 0 {
        DEFAULT_STREAM_CACHE_BYTES
    } else {
        cache_budget_bytes.max(64 * 1024)
    };
    let reader = if arriving {
        runepact_reader::open_streaming_lazy_with(source, budget, limits)?
    } else {
        runepact_reader::open_streaming_with(source, budget, limits)?
    };
    let steps = reader.order().len();
    if steps > MOST_STEPS {
        return Err(Refusal {
            code: Some(Code::SongOverPlayerLimit),
            message: format!(
                "steps: this song has {steps} steps; this player plays songs of up to {MOST_STEPS}"
            ),
        });
    }
    let left_out = (0..reader.scenes().len()).filter(|s| !reader.order().contains(s));
    let places: Vec<usize> = reader.order().iter().copied().chain(left_out).collect();
    let mut joins = StreamingJoins {
        reader: &reader,
        ids: BTreeMap::new(),
        edges: Vec::new(),
    };
    let stop = streaming_graph(&mut joins, &places, 0, Ending::Stop)?;
    let start_over = streaming_graph(&mut joins, &places, 0, Ending::StartOver)?;
    let join_edges = joins.edges.into();
    Ok(StreamingPlayableSong {
        reader,
        places,
        join_edges,
        stop,
        start_over,
    })
}

struct StreamingJoins<'a, R: ReadAt> {
    reader: &'a StreamingSong<R>,
    ids: BTreeMap<(Edge, Edge), BridgeId>,
    edges: Vec<(Edge, Edge)>,
}

impl<R: ReadAt> StreamingJoins<'_, R> {
    fn get(&mut self, from: Edge, to: Edge) -> Option<FrameJoin> {
        let join = self.reader.join(from, to)?;
        let frames = join.frames;
        let clip = (frames > 0).then(|| {
            let id = *self.ids.entry((from, to)).or_insert_with(|| {
                self.edges.push((from, to));
                BridgeId(self.edges.len() as u32 - 1)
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

fn streaming_graph<R: ReadAt>(
    joins: &mut StreamingJoins<'_, R>,
    places: &[usize],
    first: usize,
    ending: Ending,
) -> Result<PlaceGraph, Refusal> {
    let reader = joins.reader;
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
    let order_len = reader.order().len();
    let step = |place: usize| {
        let last = place + 1 == order_len;
        let to = match ending {
            _ if place >= order_len => 0,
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
        let frames = reader.scenes()[scene].frames;
        let stay = reader.stay().filter(|stay| stay.place == place);
        specs.push(PlaceSpec {
            id: theme(place),
            frames,
            seam: joins
                .get(Some(scene), Some(scene))
                .unwrap_or(FrameJoin::cut(frames, 0)),
            stay: stay.map(|stay| FrameJoin::cut(stay.frames.end as u64, stay.frames.start as u64)),
            end: joins.get(Some(scene), None),
            next: step(place),
        });
    }
    let entrance = joins.get(None, Some(places[first]));
    let silence = reader.final_silence_frames() as u64;
    PlaceGraph::new(theme(first), entrance, silence, specs, pairs).map_err(|error| Refusal {
        code: None,
        message: format!("the song's joins cannot be played: {error:?}"),
    })
}

impl<R: ReadAt + Send + 'static> StreamingPlayableSong<R> {
    /// Consumes this validated streaming song into a [`MinstrelProcess`] that streams decoded blocks through the
    /// bounded-RAM LRU cache during playback.
    pub fn into_process(self, ending: Ending, controls: Arc<MinstrelControls>) -> MinstrelProcess {
        let graph = match ending {
            Ending::Stop => self.stop,
            Ending::StartOver => self.start_over,
        };
        let mut director = JoinDirector::new(graph);
        director.set_stay_limit(1);
        let player = SongPlayer {
            backing: SongBacking::Streaming {
                reader: Box::new(self.reader),
                join_edges: self.join_edges,
                scratch: vec![0.0; 1024],
            },
            scenes: self.places,
            director,
            actions: Vec::with_capacity(8),
            sounds: None,
            frame: 0,
        };
        MinstrelProcess::with_mode(EngineMode::Song(Box::new(player)), controls)
    }
}

trait StreamingBacking: Send {
    fn read_scene_stereo(&mut self, scene_idx: usize, start_frame: u64, out: &mut [f32]);
    fn read_join_stereo(&mut self, from: Edge, to: Edge, start_frame: u64, out: &mut [f32]);
}

impl<R: ReadAt + Send> StreamingBacking for StreamingSong<R> {
    fn read_scene_stereo(&mut self, scene_idx: usize, start_frame: u64, out: &mut [f32]) {
        let entry_idx = self.scenes()[scene_idx].entry_index;
        let frames = out.len() / 2;
        out.fill(0.0);
        if let Ok(read) = self.read_audio_frames(entry_idx, start_frame, out)
            && read < frames
        {
            out[read * 2..].fill(0.0);
        }
    }

    fn read_join_stereo(&mut self, from: Edge, to: Edge, start_frame: u64, out: &mut [f32]) {
        let frames = out.len() / 2;
        out.fill(0.0);
        if let Ok(read) = self.read_join_frames(from, to, start_frame, out)
            && read < frames
        {
            out[read * 2..].fill(0.0);
        }
    }
}

enum SongBacking {
    Resident {
        song: Arc<Song>,
        clips: Arc<[Clip]>,
    },
    Streaming {
        reader: Box<dyn StreamingBacking>,
        join_edges: Arc<[(Edge, Edge)]>,
        scratch: Vec<f32>,
    },
}

/// Copies what the director names, frame by frame. Nothing is mixed: one segment sounds at a time.
pub(crate) struct SongPlayer {
    backing: SongBacking,
    /// The scene of each place.
    scenes: Vec<usize>,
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
                match &mut self.backing {
                    SongBacking::Resident { song, clips } => {
                        let clip = match *segment {
                            SegmentRef::Theme(place) => {
                                &song.scenes[self.scenes[place.0 as usize]].clip
                            }
                            SegmentRef::Bridge(join) => &clips[join.0 as usize],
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
                    SongBacking::Streaming {
                        reader,
                        join_edges,
                        scratch,
                    } => {
                        let chunk_cap = (scratch.len() / 2).max(1);
                        let mut copied = 0usize;
                        while copied < count {
                            let step = (count - copied).min(chunk_cap);
                            let slice = &mut scratch[..step * 2];
                            match *segment {
                                SegmentRef::Theme(place) => {
                                    let scene_idx = self.scenes[place.0 as usize];
                                    reader.read_scene_stereo(
                                        scene_idx,
                                        (*at + copied) as u64,
                                        slice,
                                    );
                                }
                                SegmentRef::Bridge(join) => {
                                    let (from, to) = join_edges[join.0 as usize];
                                    reader.read_join_stereo(from, to, (*at + copied) as u64, slice);
                                }
                            }
                            for f in 0..step {
                                left[done + copied + f] = slice[f * 2];
                                right[done + copied + f] = slice[f * 2 + 1];
                            }
                            copied += step;
                        }
                        *at += count;
                    }
                }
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

    pub(crate) fn seek(&mut self, target_frame: u64, controls: &MinstrelControls) {
        self.actions.clear();
        self.director.seek(target_frame, &mut self.actions);
        self.sounds = None;
        for action in self.actions.drain(..) {
            if let DirectorAction::StartSegment {
                segment,
                source_offset_frames,
                ..
            } = action
            {
                self.sounds = Some((segment, source_offset_frames as usize));
            }
        }
        self.frame = target_frame;
        let state = self.director.snapshot();
        let ended = state.end_frame.is_some_and(|end| self.frame >= end);
        controls.finished.store(ended, Ordering::Release);
        controls.publish(
            None,
            None,
            Some(state.current_theme),
            state.pending_theme,
            state.held_boundary.is_some(),
        );
    }

    pub(crate) fn save_state(&self) -> Vec<u8> {
        let dir_bytes = self.director.snapshot_state().to_bytes();
        let mut out = Vec::with_capacity(dir_bytes.len() + 12);
        out.extend_from_slice(&self.frame.to_le_bytes());
        out.extend_from_slice(&(dir_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&dir_bytes);
        out
    }

    pub(crate) fn load_state(
        &mut self,
        bytes: &[u8],
        controls: &MinstrelControls,
    ) -> Result<(), String> {
        if bytes.len() < 12 {
            return Err("truncated song checkpoint".into());
        }
        let frame = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if bytes.len() != 12 + len {
            return Err("mismatched song checkpoint length".into());
        }
        let join_state = JoinDirectorState::from_bytes(&bytes[12..]).map_err(|e| format!("{e}"))?;
        self.actions.clear();
        self.director
            .restore_state(&join_state, &mut self.actions)
            .map_err(|e| format!("{e}"))?;
        self.sounds = None;
        for action in self.actions.drain(..) {
            if let DirectorAction::StartSegment {
                segment,
                source_offset_frames,
                ..
            } = action
            {
                self.sounds = Some((segment, source_offset_frames as usize));
            }
        }
        self.frame = frame;
        let state = self.director.snapshot();
        controls.finished.store(
            state.end_frame.is_some_and(|end| self.frame >= end),
            Ordering::Release,
        );
        controls.publish(
            None,
            None,
            Some(state.current_theme),
            state.pending_theme,
            state.held_boundary.is_some(),
        );
        Ok(())
    }
}
