//! Plays a `.sasplay` song. [`open_song`] is the one way every host gets a song: it hands over bytes and does no
//! parsing of its own. The format's own reader checks and decodes them, and Wayfinder's [`JoinDirector`] decides what
//! sounds at every frame. This module copies samples.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

pub use runepact_reader::{ArtistPact, CallbackReadAt, Limits, RATE, ReadAt, ReadAtError, Refusal};
use runepact_reader::{
    Clip, Code, Edge, SEAM_FRAMES, Seam, SeamScan, Song, StreamingJoin, StreamingSong,
};
use wayfinder::{
    Alternates, BridgeId, DirectorAction, FrameJoin, JoinDirector, JoinDirectorState, PlaceGraph,
    PlaceSpec, SegmentRef, Step, ThemeId,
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
    /// For each join (`BridgeId`), `enter_at - clip_frames` so bridge playback aligns to the incoming scene's downbeat `0`.
    bridge_offsets: Arc<[i64]>,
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
        offsets: Vec::new(),
    };
    let stop = graph(&mut joins, &places, first, Ending::Stop)?;
    let start_over = graph(&mut joins, &places, first, Ending::StartOver)?;
    let clips = joins.clips.into();
    let bridge_offsets = joins.offsets.into();
    Ok(PlayableSong {
        song,
        places,
        clips,
        bridge_offsets,
        stop,
        start_over,
    })
}

/// The edges of a join and which of the joins between them it is: 0 is the first, and its alternates follow.
type Way = (Edge, Edge, usize);

/// The song's joins as the director takes them, each clip stored once.
struct Joins<'a> {
    song: &'a Song,
    ids: BTreeMap<Way, BridgeId>,
    clips: Vec<Clip>,
    offsets: Vec<i64>,
}

impl Joins<'_> {
    fn get(&mut self, from: Edge, to: Edge) -> Option<FrameJoin> {
        self.numbered(from, to, 0)
    }

    fn numbered(&mut self, from: Edge, to: Edge, number: usize) -> Option<FrameJoin> {
        let join = match number.checked_sub(1) {
            None => self.song.join(from, to)?,
            Some(other) => self.song.alternates(from, to).get(other)?,
        };
        let frames = join.clip.frames() as u64;
        let clip = (frames > 0).then(|| {
            let id = *self.ids.entry((from, to, number)).or_insert_with(|| {
                self.clips.push(join.clip.clone());
                self.offsets.push(join.enter_at as i64 - frames as i64);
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
    let graph = PlaceGraph::new(theme(first), entrance, silence, specs, pairs);
    let others = alternates(places, |from, to| {
        let count = song.alternates(from, to).len();
        let joins = (1..=count).filter_map(|number| joins.numbered(from, to, number));
        joins.collect()
    });
    let graph = graph.and_then(|graph| graph.with_alternates(others));
    graph.map_err(|error| Refusal {
        code: None,
        message: format!("the song's joins cannot be played: {error:?}"),
    })
}

/// A seed for one playing: another one each time. Nothing secret depends on it. A browser's WebAssembly has no chance of its
/// own, and gets the same seeds after every load of the page: a web host gives its own.
pub fn fresh_seed() -> u64 {
    static PLAYINGS: AtomicU64 = AtomicU64::new(0);
    RandomState::new().hash_one(PLAYINGS.fetch_add(1, Ordering::Relaxed))
}

/// How long a song lasts that nobody asks for anything.
fn frames(mut director: JoinDirector) -> u64 {
    let mut actions = Vec::new();
    while let Some(change) = director.next_change() {
        director.advance_to(change, &mut actions);
        actions.clear();
    }
    director.snapshot().end_frame.unwrap_or(0)
}

fn theme(place: usize) -> ThemeId {
    ThemeId(place as u32)
}

impl PlayableSong {
    /// What the song's artist lets charms do: for [`crate::charm_host::CharmRuntime::set_pact`].
    pub fn pact(&self) -> &ArtistPact {
        self.song.pact()
    }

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
    /// A song may have several sounds of different lengths between two scenes: this counts the first of them, and
    /// [`PlayableSong::frames_seeded`] those that one playing has.
    pub fn frames(&self) -> u64 {
        // A graph without alternates is the one that was built before they were added.
        let first = self.stop.clone().with_alternates(Vec::new());
        first.map_or(0, |graph| frames(JoinDirector::new(graph)))
    }

    /// As [`PlayableSong::frames`], for what [`PlayableSong::start_seeded`] plays.
    pub fn frames_seeded(&self, seed: u64) -> u64 {
        frames(JoinDirector::with_seed(self.stop.clone(), seed))
    }

    /// A process that plays from the start, listening to `controls`. The audio is shared, so a new one is cheap. It
    /// expects a stream at [`RATE`].
    ///
    /// Where the song has several sounds between two scenes, another one plays each time, and every playing draws anew.
    pub fn start(&self, ending: Ending, controls: Arc<MinstrelControls>) -> MinstrelProcess {
        self.start_seeded(ending, controls, fresh_seed())
    }
    /// As [`PlayableSong::start`]. The same `seed` always plays the same.
    pub fn start_seeded(
        &self,
        ending: Ending,
        controls: Arc<MinstrelControls>,
        seed: u64,
    ) -> MinstrelProcess {
        let graph = match ending {
            Ending::Stop => &self.stop,
            Ending::StartOver => &self.start_over,
        };
        let mut director = JoinDirector::with_seed(graph.clone(), seed);
        // The artist's Stay repeats its passage once in a visit.
        director.set_stay_limit(1);
        let tempos = self
            .song
            .scenes
            .iter()
            .map(|s| bpm_to_milli(s.bpm))
            .collect();
        let player = SongPlayer::new(
            SongBacking::Resident {
                song: Arc::clone(&self.song),
                clips: Arc::clone(&self.clips),
            },
            self.places.clone(),
            tempos,
            Arc::clone(&self.bridge_offsets),
            director,
        );
        MinstrelProcess::with_mode(EngineMode::Song(Box::new(player)), controls)
    }
}

/// A checked `.sasplay` song opened for bounded-RAM VFS/pak streaming via [`open_streaming_song`].
#[derive(Debug)]
pub struct StreamingPlayableSong<R: ReadAt> {
    reader: StreamingSong<R>,
    places: Vec<usize>,
    join_edges: Arc<[Way]>,
    bridge_offsets: Arc<[i64]>,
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
    let budget = budget(cache_budget_bytes);
    playable_streaming(runepact_reader::open_streaming_with(
        source, budget, limits,
    )?)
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
    let budget = budget(cache_budget_bytes);
    playable_streaming(runepact_reader::open_streaming_lazy_with(
        source, budget, limits,
    )?)
}

fn budget(cache_budget_bytes: usize) -> usize {
    if cache_budget_bytes == 0 {
        DEFAULT_STREAM_CACHE_BYTES
    } else {
        cache_budget_bytes.max(64 * 1024)
    }
}

/// The scene whose loop the reader has left out, in a song of one scene: [`Loader`] finds it. Only one that may be a fade is
/// left out.
fn open_loop<R: ReadAt>(reader: &StreamingSong<R>) -> Option<usize> {
    let &[only] = reader.order() else { return None };
    let left_out = reader.join(Some(only), Some(only)).is_none();
    (left_out && reader.scenes()[only].frames >= 2 * SEAM_FRAMES as u64).then_some(only)
}

fn playable_streaming<R: ReadAt>(
    reader: StreamingSong<R>,
) -> Result<StreamingPlayableSong<R>, Refusal> {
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
        open_loop: open_loop(&reader),
        ids: BTreeMap::new(),
        edges: Vec::new(),
        offsets: Vec::new(),
    };
    let stop = streaming_graph(&mut joins, &places, 0, Ending::Stop)?;
    let start_over = streaming_graph(&mut joins, &places, 0, Ending::StartOver)?;
    let join_edges = joins.edges.into();
    let bridge_offsets = joins.offsets.into();
    Ok(StreamingPlayableSong {
        reader,
        places,
        join_edges,
        bridge_offsets,
        stop,
        start_over,
    })
}

/// The further joins of every pair of places. The same two scenes are one way, wherever the arrangement has them: what played
/// there last does not play again at the next place.
fn alternates(
    places: &[usize],
    mut of: impl FnMut(Edge, Edge) -> Vec<FrameJoin>,
) -> Vec<Alternates> {
    let mut all = Vec::new();
    for (from, &leaves) in places.iter().enumerate() {
        for (to, &enters) in places.iter().enumerate() {
            let joins = if from == to {
                Vec::new()
            } else {
                of(Some(leaves), Some(enters))
            };
            if !joins.is_empty() {
                all.push(Alternates {
                    from: theme(from),
                    to: theme(to),
                    way: (leaves * places.len() + enters) as u32,
                    joins,
                });
            }
        }
    }
    all
}

struct StreamingJoins<'a, R: ReadAt> {
    reader: &'a StreamingSong<R>,
    /// As [`open_loop`]. Until it is found, the scene meets itself in a fade: that leaves earlier than a cut, so nothing
    /// that is heard depends on which it is.
    open_loop: Option<usize>,
    ids: BTreeMap<Way, BridgeId>,
    edges: Vec<Way>,
    offsets: Vec<i64>,
}

impl<R: ReadAt> StreamingJoins<'_, R> {
    fn get(&mut self, from: Edge, to: Edge) -> Option<FrameJoin> {
        self.numbered(from, to, 0)
    }

    fn numbered(&mut self, from: Edge, to: Edge, number: usize) -> Option<FrameJoin> {
        let (frames, leave_at, enter_at) = match streaming_join(self.reader, (from, to, number)) {
            Some(join) => (join.frames, join.leave_at, join.enter_at),
            None if from == to && number == 0 && from.is_some() && from == self.open_loop => {
                let whole = self.reader.scenes()[from?].frames as usize;
                (SEAM_FRAMES as u64, whole - SEAM_FRAMES, SEAM_FRAMES)
            }
            None => return None,
        };
        let clip = (frames > 0).then(|| {
            let id = *self.ids.entry((from, to, number)).or_insert_with(|| {
                self.edges.push((from, to, number));
                self.offsets.push(enter_at as i64 - frames as i64);
                BridgeId(self.edges.len() as u32 - 1)
            });
            (id, frames)
        });
        Some(FrameJoin {
            leave_frame: leave_at as u64,
            clip,
            enter_frame: enter_at as u64,
        })
    }
}

fn streaming_join<R: ReadAt>(
    reader: &StreamingSong<R>,
    (from, to, number): Way,
) -> Option<&StreamingJoin> {
    match number.checked_sub(1) {
        None => reader.join(from, to),
        Some(other) => reader.alternates(from, to).get(other),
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
    let graph = PlaceGraph::new(theme(first), entrance, silence, specs, pairs);
    let others = alternates(places, |from, to| {
        let count = reader.alternates(from, to).len();
        let joins = (1..=count).filter_map(|number| joins.numbered(from, to, number));
        joins.collect()
    });
    let graph = graph.and_then(|graph| graph.with_alternates(others));
    graph.map_err(|error| Refusal {
        code: None,
        message: format!("the song's joins cannot be played: {error:?}"),
    })
}

impl<R: ReadAt + Send + 'static> StreamingPlayableSong<R> {
    /// What the song's artist lets charms do: for [`crate::charm_host::CharmRuntime::set_pact`].
    pub fn pact(&self) -> &ArtistPact {
        self.reader.pact()
    }

    /// Consumes this validated streaming song into a [`MinstrelProcess`] that streams decoded blocks through the
    /// bounded-RAM LRU cache during playback.
    pub fn into_process(self, ending: Ending, controls: Arc<MinstrelControls>) -> MinstrelProcess {
        self.into_process_seeded(ending, controls, fresh_seed())
    }

    /// As [`StreamingPlayableSong::into_process`]. The same `seed` always plays the same.
    pub fn into_process_seeded(
        self,
        ending: Ending,
        controls: Arc<MinstrelControls>,
        seed: u64,
    ) -> MinstrelProcess {
        let graph = match ending {
            Ending::Stop => self.stop,
            Ending::StartOver => self.start_over,
        };
        let mut director = JoinDirector::with_seed(graph, seed);
        director.set_stay_limit(1);
        let tempos = self
            .reader
            .scenes()
            .iter()
            .map(|s| bpm_to_milli(s.bpm))
            .collect();
        let player = SongPlayer::new(
            SongBacking::Streaming {
                reader: Box::new(self.reader),
                join_edges: self.join_edges,
                scratch: vec![0.0; 1024],
            },
            self.places,
            tempos,
            self.bridge_offsets,
            director,
        );
        MinstrelProcess::with_mode(EngineMode::Song(Box::new(player)), controls)
    }
}

/// Frames of one block of an [`ArrivingSong`].
const BLOCK: usize = 4096;
const NONE: u64 = u64::MAX;
/// How many of the last half seconds tell how fast a song arrives now.
const LATELY: usize = 5;
const HALF_SECOND: u64 = RATE as u64 / 2;

/// 16-bit stereo frames, side by side.
type Block = Box<[[i16; 2]]>;

/// One piece of audio of a song that is still arriving. A block is there once it is set, and never changes again: the
/// audio thread sees it with one atomic load.
#[derive(Debug)]
struct Sound {
    frames: usize,
    blocks: Box<[OnceLock<Block>]>,
}

/// What the loader and the audio thread share. The audio thread loads and stores atomics and nothing else.
#[derive(Debug)]
struct Arrival {
    sounds: Box<[Sound]>,
    /// The sound of each scene, and of each join by its [`BridgeId`].
    scenes: Box<[usize]>,
    joins: Box<[usize]>,
    /// From Bar 1 of each scene to its musical end, without what rings on after that.
    sections: Box<[(usize, usize)]>,
    /// The sound that plays and its block, or [`NONE`]. The loader reads this and the next two one by one: a mixture of two
    /// moments makes it load a block in another order, and nothing worse.
    now: AtomicU64,
    /// The scene that plays, or that the join leads to, and the scene after it.
    scene: AtomicU64,
    after: AtomicU64,
    /// The sound of the join between those two that plays the next time, or of the song's end.
    join: AtomicU64,
    waits: AtomicBool,
    /// Frames of silence played because the sound was not there.
    waited: AtomicU64,
    /// A passage or a scene plays again now because the next scene is not there, and how often one has.
    repeats: AtomicBool,
    repeated: AtomicU64,
    /// Frames in which the song did not go on: silence and such repeats.
    stood: AtomicU64,
    loaded: AtomicU64,
    /// The song's own sounds come first. Behind them are those that were made from them.
    own: usize,
    /// The join of a song's one scene to itself, where that depends on all of its sound.
    looping: Option<BridgeId>,
    /// Whether that scene simply starts again after its last frame, once it is known. If not, the join's fade is there.
    cuts: OnceLock<bool>,
}

impl Arrival {
    /// The frames from `at` that are there side by side, at most to the end of its block.
    fn ready(&self, sound: usize, at: usize) -> Option<&[[i16; 2]]> {
        let block = self.sounds[sound].blocks.get(at / BLOCK)?.get()?;
        block.get(at % BLOCK..)
    }

    /// The song stands still because something has not arrived: this is silence.
    fn silence(&self, left: &mut [f32], right: &mut [f32]) {
        self.waited.fetch_add(left.len() as u64, Ordering::Relaxed);
        self.stood.fetch_add(left.len() as u64, Ordering::Relaxed);
        left.fill(0.0);
        right.fill(0.0);
    }
}

/// A song that plays while it arrives. Its [`Loader`] reads the sound on a thread of its own and [`ArrivingSong::start`] gives a
/// process for the audio thread, which never waits.
///
/// A scene with a passage that the artist has prepared to repeat ([`Stay`](MinstrelControls::request_stay)'s) is left only
/// when what follows is there, or will be in time if the song goes on arriving as it has: the rest of the scene, the join, and
/// the next scene up to the end of its own such passage, or whole. In time means with a tenth to spare, at the slower of two
/// speeds: since the start, and in the last 2 seconds. Until then the passage plays again, and each time it ends the song looks
/// once more. That uses up no Stay and changes no request; the song itself stands still at the passage's end.
///
/// A scene without such a passage, or behind it, is looked at in the same way one frame before the song can leave it. If what follows
/// is late, all of the scene plays again: on to its musical end, from Bar 1, and to that frame, where the song looks once more.
/// Where that is not possible, since not all of the scene is here or its own sound is late, the song plays silence, stands
/// still, and goes on at the very next frame. How a song of one
/// scene meets itself depends on all of that scene; if it is not known in time, the song stands still there too. All of the
/// decoded song is kept, as an opened [`PlayableSong`] is.
#[derive(Debug)]
pub struct ArrivingSong {
    arrival: Arc<Arrival>,
    names: Vec<(String, String)>,
    /// Tempo and energy of each scene, where the song gives them.
    feel: Vec<(Option<f64>, Option<f64>)>,
    order: Vec<usize>,
    stay_place: Option<usize>,
    pact: ArtistPact,
    places: Vec<usize>,
    bridge_offsets: Arc<[i64]>,
    stop: PlaceGraph,
    start_over: PlaceGraph,
}

/// Reads an [`ArrivingSong`]'s sound, in the order in which it plays, and first what playback waits for or will need for the
/// scene that was asked for.
#[derive(Debug)]
pub struct Loader<R> {
    reader: StreamingSong<R>,
    arrival: Arc<Arrival>,
    /// Every sound, in the order in which the arrangement comes to it; then the others.
    plan: Vec<usize>,
    scratch: Vec<f32>,
    /// Looks for the loop of a song's one scene, while that is not known.
    scan: Option<LoopScan>,
}

#[derive(Debug)]
struct LoopScan {
    seam: SeamScan,
    /// The scene's sound, its next block to look at, and the sound of the fade.
    scene: usize,
    block: usize,
    fade: usize,
}

/// Opens a song that is still arriving. This reads its directory and manifest from `source`, and no sound yet.
pub fn open_arriving_song<R: ReadAt>(
    source: R,
    limits: &Limits,
) -> Result<(ArrivingSong, Loader<R>), Refusal> {
    // The blocks are kept here, so the reader needs no cache beyond the block in hand.
    let song = playable_streaming(runepact_reader::open_streaming_unlooped_with(
        source,
        64 * 1024,
        limits,
    )?)?;
    let mut reader = song.reader;
    let empty = |frames: usize| Sound {
        frames,
        blocks: (0..frames.div_ceil(BLOCK))
            .map(|_| OnceLock::new())
            .collect(),
    };
    let entries = reader.entries().iter();
    let mut sounds: Vec<Sound> = entries.map(|e| empty(e.frames as usize)).collect();
    let own = sounds.len();
    let open_loop = open_loop(&reader);
    let (mut joins, mut looping) = (Vec::new(), None);
    for &(from, to, number) in song.join_edges.iter() {
        if from == to && number == 0 && from.is_some() && from == open_loop {
            looping = Some(BridgeId(joins.len() as u32));
            joins.push(sounds.len());
            sounds.push(empty(SEAM_FRAMES));
            continue;
        }
        let join = streaming_join(&reader, (from, to, number));
        let join = join.map(|j| (j.entry_index, j.frames as usize));
        let (entry, frames) = join.unwrap_or((None, 0));
        joins.push(entry.unwrap_or(sounds.len()));
        if entry.is_none() {
            // The seam of a scene, which the reader made when it opened.
            let mut seam = vec![0.0; frames * 2];
            reader.read_join_frames(from, to, 0, &mut seam)?;
            let sound = empty(frames);
            for (block, samples) in sound.blocks.iter().zip(seam.chunks(BLOCK * 2)) {
                let _ = block.set(whole(samples));
            }
            sounds.push(sound);
        }
    }
    let scenes = reader.scenes().iter();
    let arrival = Arc::new(Arrival {
        scenes: scenes.clone().map(|s| s.entry_index).collect(),
        joins: joins.into(),
        sections: (scenes.clone())
            .map(|s| {
                let end = (s.frames as usize).saturating_sub(s.tail_frames());
                (s.pickup_frames().min(end), end)
            })
            .collect(),
        sounds: sounds.into(),
        now: AtomicU64::new(NONE),
        scene: AtomicU64::new(NONE),
        after: AtomicU64::new(NONE),
        join: AtomicU64::new(NONE),
        waits: AtomicBool::new(false),
        waited: AtomicU64::new(0),
        repeats: AtomicBool::new(false),
        repeated: AtomicU64::new(0),
        stood: AtomicU64::new(0),
        loaded: AtomicU64::new(0),
        own,
        looping,
        cuts: OnceLock::new(),
    });
    let scan = open_loop.zip(looping).map(|(only, looping)| {
        let (scene, fade) = (arrival.scenes[only], arrival.joins[looping.0 as usize]);
        LoopScan {
            seam: SeamScan::new(arrival.sounds[scene].frames),
            scene,
            block: 0,
            fade,
        }
    });
    let mut plan = Vec::new();
    let mut before = None;
    for &scene in reader.order() {
        let join = (song.join_edges.iter()).position(|e| *e == (before, Some(scene), 0));
        plan.extend(join.map(|j| arrival.joins[j]));
        plan.push(arrival.scenes[scene]);
        before = Some(scene);
    }
    plan.extend(0..arrival.sounds.len());
    let arriving = ArrivingSong {
        arrival: Arc::clone(&arrival),
        feel: scenes.clone().map(|s| (s.bpm, s.energy())).collect(),
        names: scenes.map(|s| (s.id.clone(), s.name.clone())).collect(),
        order: reader.order().to_vec(),
        stay_place: reader.stay().map(|stay| stay.place),
        pact: reader.pact().clone(),
        places: song.places,
        bridge_offsets: song.bridge_offsets,
        stop: song.stop,
        start_over: song.start_over,
    };
    let loader = Loader {
        reader,
        arrival,
        plan,
        scratch: vec![0.0; BLOCK * 2],
        scan,
    };
    Ok((arriving, loader))
}

/// The reader's samples are whole numbers of 16 bits over 32,768.
fn whole(samples: &[f32]) -> Block {
    let frames = samples.as_chunks::<2>().0.iter();
    frames.map(|f| f.map(|s| (s * 32_768.0) as i16)).collect()
}

impl ArrivingSong {
    /// What the song's artist lets charms do: for [`crate::charm_host::CharmRuntime::set_pact`].
    pub fn pact(&self) -> &ArtistPact {
        &self.pact
    }

    /// Id and name of each scene, sorted by id as in [`Song::scenes`].
    pub fn scenes(&self) -> &[(String, String)] {
        &self.names
    }

    /// A scene's tempo in beats a minute, when the song gives one.
    pub fn bpm(&self, scene: usize) -> Option<f64> {
        self.feel.get(scene)?.0
    }

    /// A scene's energy from 0 to 1, when the song gives one.
    pub fn energy(&self, scene: usize) -> Option<f64> {
        self.feel.get(scene)?.1
    }

    /// The scenes in the order of the arrangement.
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// The place in [`Self::order`] whose passage a listener may repeat.
    pub fn stay_place(&self) -> Option<usize> {
        self.stay_place
    }

    /// As [`PlayableSong::places`].
    pub fn places(&self) -> &[usize] {
        &self.places
    }

    /// As [`PlayableSong::theme`].
    pub fn theme(&self, place: usize) -> Option<ThemeId> {
        (place < self.places.len()).then(|| theme(place))
    }

    /// Frames of sound that are here, and all there are.
    pub fn loaded(&self) -> (u64, u64) {
        let all = self.arrival.sounds[..self.arrival.own]
            .iter()
            .map(|s| s.frames as u64)
            .sum();
        (self.arrival.loaded.load(Ordering::Relaxed), all)
    }

    /// Whether playback waits for sound now.
    pub fn waits(&self) -> bool {
        self.arrival.waits.load(Ordering::Relaxed)
    }

    /// The frames of silence that waiting has cost so far. The song did not go on in them.
    pub fn waited(&self) -> u64 {
        self.arrival.waited.load(Ordering::Relaxed)
    }

    /// Whether a passage or a scene plays again now because what follows is not there yet.
    pub fn repeats(&self) -> bool {
        self.arrival.repeats.load(Ordering::Relaxed)
    }

    /// Frames in which the song did not go on so far: those of [`Self::waited`], and what played again.
    pub fn stood(&self) -> u64 {
        self.arrival.stood.load(Ordering::Relaxed)
    }

    /// How many times a passage or a scene has played again for that reason.
    pub fn repeated(&self) -> u64 {
        self.arrival.repeated.load(Ordering::Relaxed)
    }

    /// As [`PlayableSong::start`].
    pub fn start(&self, ending: Ending, controls: Arc<MinstrelControls>) -> MinstrelProcess {
        self.start_seeded(ending, controls, fresh_seed())
    }

    /// As [`PlayableSong::start_seeded`].
    pub fn start_seeded(
        &self,
        ending: Ending,
        controls: Arc<MinstrelControls>,
        seed: u64,
    ) -> MinstrelProcess {
        let graph = match ending {
            Ending::Stop => &self.stop,
            Ending::StartOver => &self.start_over,
        };
        let mut director = JoinDirector::with_seed(graph.clone(), seed);
        director.set_stay_limit(1);
        self.arrival.now.store(NONE, Ordering::Relaxed);
        self.arrival.scene.store(NONE, Ordering::Relaxed);
        self.arrival.after.store(NONE, Ordering::Relaxed);
        self.arrival.join.store(NONE, Ordering::Relaxed);
        self.arrival.waits.store(false, Ordering::Relaxed);
        self.arrival.repeats.store(false, Ordering::Relaxed);
        let tempos = self
            .feel
            .iter()
            .map(|&(bpm, _)| bpm_to_milli(bpm))
            .collect();
        let player = SongPlayer::new(
            SongBacking::Arriving(Arc::clone(&self.arrival)),
            self.places.clone(),
            tempos,
            Arc::clone(&self.bridge_offsets),
            director,
        );
        MinstrelProcess::with_mode(EngineMode::Song(Box::new(player)), controls)
    }
}

impl<R: ReadAt> Loader<R> {
    /// Loads one block, and waits for the source as long as that takes. `false`: the whole song is here. After an error the same
    /// block is tried again by the next call.
    pub fn step(&mut self) -> Result<bool, Refusal> {
        let Some((sound, block)) = self.choose() else {
            return Ok(false);
        };
        let all = &self.arrival.sounds[sound];
        let frames = (all.frames - block * BLOCK).min(BLOCK);
        let out = &mut self.scratch[..frames * 2];
        let from = (block * BLOCK) as u64;
        let read = self.reader.read_audio_frames(sound, from, out)?;
        if read != frames {
            return Err(Refusal {
                code: Some(Code::ArchiveMalformed),
                message: "a sound is shorter than the song says".into(),
            });
        }
        let _ = all.blocks[block].set(whole(out));
        self.arrival
            .loaded
            .fetch_add(frames as u64, Ordering::Relaxed);
        self.find_loop();
        Ok(true)
    }

    /// Looks at the blocks of a song's one scene in their order, as far as they are here. After the last it says how the
    /// scene meets itself.
    fn find_loop(&mut self) {
        let Some(mut scan) = self.scan.take() else {
            return;
        };
        let blocks = &self.arrival.sounds[scan.scene].blocks;
        while let Some(block) = blocks.get(scan.block) {
            let Some(block) = block.get() else {
                self.scan = Some(scan);
                return;
            };
            scan.seam.add(block);
            scan.block += 1;
        }
        let fade = match scan.seam.finish() {
            Some(Seam::Fade(fade)) => Some(fade),
            _ => None,
        };
        // The fade is one block, and there before the audio thread learns of it.
        let cuts = fade.is_none();
        if let (Some(fade), Some(block)) = (fade, self.arrival.sounds[scan.fade].blocks.first()) {
            let _ = block.set(fade);
        }
        let _ = self.arrival.cuts.set(cuts);
    }

    /// The source, to ask how it goes.
    pub fn source(&self) -> &R {
        self.reader.source()
    }

    /// The first block that is not here, in the order of playing: what sounds; the scene its join leads to;
    /// the join after that and its scene; and from there on the arrangement.
    fn choose(&self) -> Option<(usize, usize)> {
        let all = &self.arrival;
        let missing = |sound: usize, from: usize| {
            let blocks = all.sounds[..all.own].get(sound)?.blocks.iter().enumerate();
            (blocks.skip(from).find(|(_, b)| b.get().is_none())).map(|(b, _)| (sound, b))
        };
        let whole = |sound: usize| missing(sound, 0);
        let read = |of: &AtomicU64| Some(of.load(Ordering::Relaxed)).filter(|v| *v != NONE);
        let (scene, after) = (read(&all.scene), read(&all.after));
        let (scene, after) = (scene.map(|s| s as usize), after.map(|s| s as usize));

        if let Some(now) = read(&all.now) {
            let (sound, block) = ((now >> 32) as usize, now as u32 as usize);
            let found = missing(sound, block);
            let joined = scene.map(|s| all.scenes[s]).filter(|s| *s != sound);
            if let Some(found) = found.or_else(|| joined.and_then(whole)) {
                return Some(found);
            }
        }
        if let Some(found) = read(&all.join).and_then(|join| whole(join as usize)) {
            return Some(found);
        }
        let from = after.or(scene).map(|s| all.scenes[s]);
        let from = self.plan.iter().position(|s| Some(*s) == from).unwrap_or(0);
        let mut plan = self.plan.iter().cycle().skip(from).take(self.plan.len());
        plan.find_map(|s| whole(*s))
    }
}

trait StreamingBacking: Send {
    fn read_scene_stereo(&mut self, scene_idx: usize, start_frame: u64, out: &mut [f32]);
    fn read_join_stereo(&mut self, join: Way, start_frame: u64, out: &mut [f32]);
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

    fn read_join_stereo(&mut self, (from, to, number): Way, start_frame: u64, out: &mut [f32]) {
        let frames = out.len() / 2;
        out.fill(0.0);
        let read = match number.checked_sub(1) {
            None => self.read_join_frames(from, to, start_frame, out),
            Some(other) => self.read_alternate_frames(from, to, other, start_frame, out),
        };
        if let Ok(read) = read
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
        join_edges: Arc<[Way]>,
        scratch: Vec<f32>,
    },
    Arriving(Arc<Arrival>),
}

/// Copies what the director names, frame by frame. Nothing is mixed: one segment sounds at a time.
pub(crate) struct SongPlayer {
    backing: SongBacking,
    /// The scene of each place.
    scenes: Vec<usize>,
    /// Tempo of each scene in milli-BPM, where the song specifies one.
    tempos: Box<[Option<u32>]>,
    /// For each join (`BridgeId`), `enter_at - clip_frames`.
    bridge_offsets: Arc<[i64]>,
    director: JoinDirector,
    /// Room for the director's actions: at most four come back at once.
    actions: Vec<DirectorAction>,
    /// What sounds, and its next frame.
    sounds: Option<(SegmentRef, usize)>,
    /// The next frame to render, counted from the start of the song.
    frame: u64,
    /// The theme that sounds or is being entered.
    theme: ThemeId,
    /// Themes entered, and the frames, until [`SongPlayer::entered`] takes them.
    changes: Vec<(u64, ThemeId)>,
    /// Whether the song stood still at the end of the last block because it has not arrived.
    waiting: bool,
    /// The next frame of what plays again while the song stands still: of a passage, at its end, or of the whole scene, one
    /// frame before the song can leave it.
    again: Option<usize>,
    /// Frames of the song at the end of the last block, after it last stood still.
    run: usize,
    /// The song has gone on in the middle of a block, until [`SongPlayer::went_on`] takes it.
    went_on: bool,
    /// How fast the song arrives.
    pace: Pace,
    /// The song's one scene, while it is not known here how it meets itself.
    open_loop: Option<ThemeId>,
    /// The song stands still where its scene meets itself, until that is known.
    at_loop: bool,
    /// The last jump went over that point. It is made again when it is known.
    jump: bool,
}

/// What plays again while the song stands still at frame `home` of the scene: from there to `end`, from `start`, and to `home`.
/// A prepared passage ends where the song stands.
struct Refrain {
    start: usize,
    end: usize,
    home: usize,
}

/// How fast a song arrives, in frames that came per frame that was rendered.
#[derive(Debug, Default)]
struct Pace {
    /// Frames rendered, also those in which the song stood still, and those that had come before the first of them.
    rendered: u64,
    before: u64,
    /// What had come at the start of each of the last half seconds, the newest first, and the frames since the newest.
    halves: [u64; LATELY],
    since: u64,
}

impl Pace {
    /// Before every block.
    fn block(&mut self, loaded: u64, frames: u64) {
        if self.rendered == 0 {
            self.before = loaded;
            self.halves = [loaded; LATELY];
        }
        if self.since >= HALF_SECOND {
            self.halves.rotate_right(1);
            self.halves[0] = loaded;
            self.since = 0;
        }
        self.since += frames;
        self.rendered += frames;
    }

    /// Whether `missing` frames come before `ahead` are played, with a tenth to spare.
    fn in_time(&self, loaded: u64, missing: u64, ahead: u64) -> bool {
        let at = |came: u64, frames: u64| {
            u128::from(missing) * u128::from(frames) * 10
                <= u128::from(ahead) * u128::from(came) * 9
        };
        let lately = (LATELY as u64 - 1) * HALF_SECOND + self.since;
        let first = self.halves[LATELY - 1];
        at(loaded - self.before, self.rendered) && at(loaded - first, lately.min(self.rendered))
    }
}

fn copy(frames: &[[i16; 2]], left: &mut [f32], right: &mut [f32]) {
    for ((l, r), frame) in left.iter_mut().zip(right).zip(frames) {
        *l = f32::from(frame[0]) / 32_768.0;
        *r = f32::from(frame[1]) / 32_768.0;
    }
}

/// Changes that can wait to be taken. A block has one or two.
const CHANGES: usize = 16;

fn bpm_to_milli(bpm: Option<f64>) -> Option<u32> {
    let bpm = bpm.filter(|&b| b.is_finite() && b > 0.0)?;
    Some((bpm * 1000.0).round().clamp(1_000.0, 999_000.0) as u32)
}

impl SongPlayer {
    fn new(
        backing: SongBacking,
        scenes: Vec<usize>,
        tempos: Box<[Option<u32>]>,
        bridge_offsets: Arc<[i64]>,
        director: JoinDirector,
    ) -> Self {
        let theme = director.snapshot().current_theme;
        let open_loop = match &backing {
            SongBacking::Arriving(arrival) => arrival.looping.map(|_| theme),
            _ => None,
        };
        Self {
            backing,
            scenes,
            tempos,
            bridge_offsets,
            director,
            actions: Vec::with_capacity(8),
            sounds: None,
            frame: 0,
            theme,
            changes: Vec::with_capacity(CHANGES),
            waiting: false,
            again: None,
            run: 0,
            went_on: false,
            pace: Pace::default(),
            open_loop,
            at_loop: false,
            jump: false,
        }
    }

    pub(crate) fn scene_milli_bpm(&self) -> Option<u32> {
        let scene_idx = *self.scenes.get(self.theme.0 as usize)?;
        self.tempos.get(scene_idx).copied().flatten()
    }

    /// Signed scene-local frame (`48_000 Hz`, where `0` is Bar 1, Beat 1 of the active/incoming scene) at the end of the
    /// last rendered block, or `None` while waiting in silence or after the song ends.
    pub(crate) fn scene_frame(&self) -> Option<i64> {
        if let Some(from) = self.again {
            return Some(from as i64);
        }
        if self.waiting {
            return None;
        }
        match self.sounds {
            Some((SegmentRef::Theme(_), at)) => Some(at as i64),
            Some((SegmentRef::Bridge(id), at)) => {
                let offset = self.bridge_offsets.get(id.0 as usize).copied().unwrap_or(0);
                Some(at as i64 + offset)
            }
            None => None,
        }
    }

    pub(crate) fn frame(&self) -> u64 {
        self.frame
    }

    pub(crate) fn theme(&self) -> ThemeId {
        self.theme
    }

    pub(crate) fn waits(&self) -> bool {
        self.waiting
    }

    /// Whether a passage plays again while the song stands still: it sounds, and its beats go on.
    pub(crate) fn plays_again(&self) -> bool {
        self.again.is_some()
    }

    /// How many of the last rendered frames are the song's own, without a stop between them.
    pub(crate) fn run(&self) -> usize {
        self.run
    }

    pub(crate) fn went_on(&mut self) -> bool {
        std::mem::take(&mut self.went_on)
    }

    /// The join by which the song leaves this scene, as far as is known now.
    fn way_out(&self, spec: &PlaceSpec) -> Option<FrameJoin> {
        let now = self.director.snapshot();
        match now.pending_theme {
            Some(next) => self.director.next_join(spec.id, next),
            None if now.pending_end => spec.end,
            None => Some(spec.seam),
        }
    }

    /// What plays again if what follows frame `at` of `place` is late there, or for a frame before that the next such place.
    fn refrain(&self, arrival: &Arrival, place: ThemeId, at: usize) -> Option<Refrain> {
        let spec = self.director.graph().place(place)?;
        if let Some(passage) = spec.stay.filter(|p| p.leave_frame >= at as u64) {
            let end = passage.leave_frame as usize;
            return Some(Refrain {
                start: passage.enter_frame as usize,
                end,
                home: end,
            });
        }
        let scene = self.scenes[place.0 as usize];
        let (start, end) = arrival.sections[scene];
        // While it plays again, a request can change the way out, and not where the song stands.
        let home = if self.again.is_some() {
            at
        } else {
            // Before the scene's own ways on, too: a listener can still take a request back.
            let ways = [self.way_out(spec), Some(spec.seam), spec.end];
            let leave = ways.iter().flatten().map(|join| join.leave_frame).min();
            end.min(leave? as usize).checked_sub(1)?
        };
        // The step at its start is gone before the song goes on.
        if home < at || home < start + SEAM_FRAMES {
            return None;
        }
        Some(Refrain { start, end, home })
    }

    /// Whether all that follows the passage is there or will be in time: to the end of this scene's pass, the join, and the next
    /// scene to its own safe point. Nothing may come later than it is played.
    fn follows(&self, arrival: &Arrival, place: ThemeId, from: u64) -> bool {
        let (graph, now) = (self.director.graph(), self.director.snapshot());
        let Some(spec) = graph.place(place) else {
            return true;
        };
        let sound = |place: ThemeId| arrival.scenes[self.scenes[place.0 as usize]];
        let next = match now.pending_theme {
            Some(next) => graph.place(next),
            None if now.pending_end => None,
            None => Some(spec),
        };
        let join = self.way_out(spec);
        // A loop that is not known yet counts as its fade: that is there once all of the scene is.
        let leave = join.map_or(spec.frames, |join| join.leave_frame);
        let clip = join.and_then(|join| join.clip);
        let clip = clip.map(|(clip, frames)| (arrival.joins[clip.0 as usize], 0..frames));
        let next = next.map(|next| {
            let enter = join.map_or(0, |join| join.enter_frame);
            let safe = (next.stay.map(|stay| stay.leave_frame)).filter(|end| *end > enter);
            (sound(next.id), enter..safe.unwrap_or(next.frames))
        });

        let loaded = arrival.loaded.load(Ordering::Relaxed);
        // Frames until the part is played, and those that are not here and come before it.
        let (mut ahead, mut missing) = (0, 0);
        for (sound, part) in [Some((sound(place), from..leave)), clip, next]
            .into_iter()
            .flatten()
        {
            let sound = &arrival.sounds[sound];
            // The loader takes this scene from here to its end, and the others whole.
            let first = if ahead == 0 {
                part.start as usize / BLOCK
            } else {
                0
            };
            for (b, block) in sound.blocks.iter().enumerate().skip(first) {
                if block.get().is_some() {
                    continue;
                }
                let start = (b * BLOCK) as u64;
                missing += (sound.frames as u64 - start).min(BLOCK as u64);
                let needed = start < part.end && start + BLOCK as u64 > part.start;
                let when = ahead + start.saturating_sub(part.start);
                if needed && !self.pace.in_time(loaded, missing, when) {
                    return false;
                }
            }
            ahead += part.end.saturating_sub(part.start);
        }
        true
    }

    /// Where the song may stand still and what follows has not arrived: plays the passage or the scene again, for at most the
    /// rest of the block. Gives the frames played; 0 when the song goes on.
    fn play_again(&mut self, left: &mut [f32], right: &mut [f32]) -> usize {
        let SongBacking::Arriving(arrival) = &self.backing else {
            return 0;
        };
        let Some((SegmentRef::Theme(place), at)) = self.sounds else {
            return 0;
        };
        let refrain = self.refrain(arrival, place, at);
        let Some(Refrain { start, end, home }) = refrain.filter(|r| r.home == at) else {
            return 0;
        };
        let sound = arrival.scenes[self.scenes[place.0 as usize]];
        let from = match self.again {
            Some(from) if from != home => from,
            _ if self.follows(arrival, place, at as u64) => {
                self.went_on |= self.again.take().is_some();
                return 0;
            }
            _ => {
                // After a jump into the scene its start may not be here.
                let blocks = &arrival.sounds[sound].blocks[start / BLOCK..end.div_ceil(BLOCK)];
                if blocks.iter().any(|block| block.get().is_none()) {
                    self.again = None;
                    return 0;
                }
                arrival.repeated.fetch_add(1, Ordering::Relaxed);
                if home == end { start } else { home }
            }
        };
        let Some(frames) = arrival.ready(sound, from) else {
            return 0;
        };
        let to = if from < home { home } else { end };
        let count = frames.len().min(to - from).min(left.len());
        copy(&frames[..count], left, right);
        if home != end && from < start + SEAM_FRAMES {
            // A scene need not meet itself: the step from its end to its start goes away little by little.
            let edge = |at: usize| arrival.ready(sound, at).map_or([0; 2], |frames| frames[0]);
            let (last, first) = (edge(end - 1), edge(start));
            for (side, out) in [left, right].into_iter().enumerate() {
                let step = (f32::from(last[side]) - f32::from(first[side])) / 32_768.0;
                for (i, sample) in (from - start..SEAM_FRAMES).zip(&mut out[..count]) {
                    let rest = 1.0 - (i + 1) as f32 / SEAM_FRAMES as f32;
                    *sample = (*sample + step * rest).clamp(-1.0, 1.0);
                }
            }
        }
        arrival.stood.fetch_add(count as u64, Ordering::Relaxed);
        let next = from + count;
        self.again = Some(if next == end && home != end {
            start
        } else {
            next
        });
        count
    }

    pub(crate) fn end(&self) -> Option<u64> {
        self.director.snapshot().end_frame
    }

    /// Gives the themes entered since the last call, in order, until `take` says that one is not heard yet.
    pub(crate) fn entered(&mut self, mut take: impl FnMut(u64, ThemeId) -> bool) {
        let taken = self
            .changes
            .iter()
            .take_while(|&&(frame, theme)| take(frame, theme))
            .count();
        self.changes.drain(..taken);
    }

    /// After a jump: the theme is a new one, and nothing was entered on the way.
    fn arrive(&mut self, theme: ThemeId) {
        self.theme = theme;
        self.changes.clear();
        self.waiting = false;
        self.again = None;
        self.run = 0;
        self.went_on = false;
        self.at_loop = false;
    }

    /// Takes what the loader has found about the loop of the song's one scene. Until then the director has the fade, which
    /// leaves before a cut does.
    fn learn_loop(&mut self) {
        let (Some(place), SongBacking::Arriving(arrival)) = (self.open_loop, &self.backing) else {
            return;
        };
        let Some(&cuts) = arrival.cuts.get() else {
            return;
        };
        self.open_loop = None;
        let jump = std::mem::take(&mut self.jump);
        let frames = self.director.graph().place(place).map(|spec| spec.frames);
        let Some(frames) = frames.filter(|_| cuts) else {
            return;
        };
        let cut = FrameJoin::cut(frames, 0);
        if jump || self.director.set_seam(place, cut).is_err() {
            // The director is behind a loop that it has made up: once more from the start.
            self.actions.clear();
            self.director.seek(0, &mut self.actions);
            let _ = self.director.set_seam(place, cut);
            self.jump_to(self.frame);
        }
    }

    /// Whether the song's one scene meets itself at this frame, or is in the fade that it may have there.
    fn meets_itself(&self) -> bool {
        let fade = match &self.backing {
            SongBacking::Arriving(arrival) => arrival.looping.map(SegmentRef::Bridge),
            _ => None,
        };
        self.director.next_seam().is_some_and(|at| at <= self.frame)
            || Some(self.director.snapshot().active) == fade
    }

    /// Takes every change due at the frame that is rendered next. At a loop that is not known yet it takes none.
    fn change(&mut self) {
        self.learn_loop();
        self.at_loop = self.open_loop.is_some() && (self.jump || self.meets_itself());
        if self.at_loop {
            return;
        }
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
        let theme = self.director.snapshot().current_theme;
        if theme != self.theme {
            self.theme = theme;
            if self.changes.len() < CHANGES {
                self.changes.push((self.frame, theme));
            }
        }
    }

    pub(crate) fn render(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        controls: &MinstrelControls,
    ) {
        self.waiting = false;
        if let SongBacking::Arriving(arrival) = &self.backing {
            let loaded = arrival.loaded.load(Ordering::Relaxed);
            self.pace.block(loaded, left.len() as u64);
        }
        // What happens at this block's first frame is committed; from the next frame on, a request can change it.
        self.change();
        let now = self.frame;
        let (mut stay, mut scene) = (None, None);
        // At a loop that is not known nobody can say whether a request is in time: it is answered when the song goes on.
        if !self.at_loop {
            let asked = controls.pending_theme.swap(u32::MAX, Ordering::AcqRel);
            if asked != u32::MAX {
                let answer = self.director.request(ThemeId(asked), now);
                scene = Some(SceneCode::from_answer(answer));
            }
            if controls.finish.swap(false, Ordering::AcqRel) {
                scene = Some(SceneCode::from_answer(self.director.finish(now)));
            }
            // After the scene request, so that a Stay asked for in the same block takes it back.
            stay = match controls.stay_command.swap(STAY_NONE, Ordering::AcqRel) {
                STAY_NONE => None,
                STAY_REQUEST => Some(StayCode::from_stay(self.director.stay(now))),
                _ => Some(StayCode::from_withdrawal(self.director.withdraw_stay(now))),
            };
        }

        let mut done = 0;
        while done < left.len() {
            self.change();
            let again = self.play_again(&mut left[done..], &mut right[done..]);
            if again > 0 {
                // The song stands still at the end of the passage, and the rest of this block is decided there again.
                self.run = 0;
                self.waiting = true;
                done += again;
                continue;
            }
            if let SongBacking::Arriving(arrival) = &self.backing
                && self.at_loop
            {
                arrival.silence(&mut left[done..], &mut right[done..]);
                self.waiting = true;
                self.run = 0;
                break;
            }
            self.waiting = false;
            let change = self.director.next_change().unwrap_or(u64::MAX);
            let room = (left.len() - done) as u64;
            let mut count = room.min(change.saturating_sub(self.frame)).max(1) as usize;
            if let SongBacking::Arriving(arrival) = &self.backing
                && let Some((SegmentRef::Theme(place), at)) = self.sounds
                && let Some(refrain) = self.refrain(arrival, place, at)
                && refrain.home > at
            {
                count = count.min(refrain.home - at);
            }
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
                                    let join = join_edges[join.0 as usize];
                                    reader.read_join_stereo(join, (*at + copied) as u64, slice);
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
                    SongBacking::Arriving(arrival) => {
                        let sound = match *segment {
                            SegmentRef::Theme(place) => {
                                arrival.scenes[self.scenes[place.0 as usize]]
                            }
                            SegmentRef::Bridge(join) => arrival.joins[join.0 as usize],
                        };
                        let block = ((sound as u64) << 32) | (*at / BLOCK) as u64;
                        arrival.now.store(block, Ordering::Relaxed);
                        let Some(frames) = arrival.ready(sound, *at) else {
                            // The song stands still: the rest of the call is silence, and nothing below moves.
                            arrival.silence(&mut left[done..], &mut right[done..]);
                            self.waiting = true;
                            self.run = 0;
                            break;
                        };
                        count = count.min(frames.len());
                        copy(&frames[..count], &mut left[done..], &mut right[done..]);
                        *at += count;
                    }
                }
            }
            done += count;
            self.run += count;
            self.frame += count as u64;
        }

        let state = self.director.snapshot();
        if let SongBacking::Arriving(arrival) = &self.backing {
            let scene = |place: ThemeId| self.scenes[place.0 as usize] as u64;
            (arrival.scene).store(scene(state.current_theme), Ordering::Relaxed);
            // While a join plays nothing is pending yet, and what will be is known.
            let place = self.director.graph().place(state.current_theme);
            let own = match (state.active, place.map(|place| place.next)) {
                (SegmentRef::Bridge(_), Some(Step::To(to))) => Some(to),
                _ => None,
            };
            let to = state.pending_theme.or(own);
            arrival
                .after
                .store(to.map_or(NONE, scene), Ordering::Relaxed);
            let next = |to| self.director.next_join(state.current_theme, to);
            let end = place.filter(|_| state.pending_end).and_then(|p| p.end);
            let join = to.and_then(next).or(end).and_then(|join| join.clip);
            let sound = |(clip, _): (BridgeId, u64)| arrival.joins[clip.0 as usize] as u64;
            arrival
                .join
                .store(join.map_or(NONE, sound), Ordering::Relaxed);
            let waits = self.waiting && self.again.is_none();
            arrival.waits.store(waits, Ordering::Relaxed);
            (arrival.repeats).store(self.again.is_some(), Ordering::Relaxed);
        }
        let coming = self.director.pending();
        controls.publish(
            stay,
            scene,
            Some(state.current_theme),
            coming
                .map(|change| change.to)
                .filter(|to| *to != ThemeId::END),
            coming.into(),
            state.held_boundary.is_some(),
        );
        if state.end_frame.is_some_and(|end| self.frame >= end) {
            controls.finished.store(true, Ordering::Release);
        }
    }

    /// The director and the sound are at this frame of the song.
    fn jump_to(&mut self, frame: u64) {
        self.actions.clear();
        self.director.seek(frame, &mut self.actions);
        self.frame = frame;
        self.start_here();
    }

    /// What the director has started sounds from here on, after a jump.
    fn start_here(&mut self) {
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
        self.arrive(self.director.snapshot().current_theme);
    }

    pub(crate) fn seek(&mut self, target_frame: u64, controls: &MinstrelControls) {
        self.jump_to(target_frame);
        let state = self.director.snapshot();
        self.jump = state.loop_count > 0;
        let ended = state.end_frame.is_some_and(|end| self.frame >= end);
        controls.finished.store(ended, Ordering::Release);
        let coming = self.director.pending();
        controls.publish(
            None,
            None,
            Some(state.current_theme),
            coming
                .map(|change| change.to)
                .filter(|to| *to != ThemeId::END),
            coming.into(),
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
        // The director was last asked within the block that had just been rendered.
        let since = frame.checked_sub(join_state.cursor_frame());
        let Some(since) = since.filter(|since| *since <= u64::from(RATE)) else {
            return Err("the song checkpoint is at two places".into());
        };
        self.actions.clear();
        self.director
            .restore_state(&join_state, &mut self.actions)
            .map_err(|e| format!("{e}"))?;
        self.frame = frame;
        self.start_here();
        if let Some((_, at)) = &mut self.sounds {
            *at += since as usize;
        }
        self.jump = false;
        let state = self.director.snapshot();
        controls.finished.store(
            state.end_frame.is_some_and(|end| self.frame >= end),
            Ordering::Release,
        );
        let coming = self.director.pending();
        controls.publish(
            None,
            None,
            Some(state.current_theme),
            coming
                .map(|change| change.to)
                .filter(|to| *to != ThemeId::END),
            coming.into(),
            state.held_boundary.is_some(),
        );
        Ok(())
    }
}
