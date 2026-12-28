//! `minstrel-engine`: headless 6-platform audio player engine built on Signals & Sorcery Rust components.
//!
//! Wires `aethergate`, `scriptorium-codec`, `cantrips`, `orrery-time`, and `wayfinder` into a single
//! `aethergate::Process` that runs identically on macOS, Windows, Linux, Web/WASM (`aethergate-web`),
//! iOS (`aethergate-ios`), and Android (`aethergate-android`).
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

pub mod android_play;
pub mod song;

/// The example of the repository's README is a test.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use aethergate::{Granted, Io, Process};
use cantrips::biquad::{Biquad, BiquadConfig};
use cantrips::delay::{DelayConfig, StereoDelay};
use cantrips::gain::{Gain, GainConfig};
use cantrips::limiter::{Limiter, LimiterConfig};
use cantrips::meter::peak_and_mean_square;
use orrery_time::{Grid, MAX_TICKS, MeterChange, PPQ, TempoChange, TempoMap};
use procession::{Body as ProcessionBody, LaneId, Player as ProcessionPlayer, RegionId, SourcePos};
use runepact::{SasplayManifest, SyncMode, TransitionKindSpec};
use scriptorium_codec::{decode as decode_wav_aiff, qoa};
use wayfinder::{
    BridgeId, BridgeSpec, Director, DirectorAction, RequestAccepted, RequestRefusal, SegmentRef,
    StayAccepted, StayRefusal, SyncRule, ThemeId, ThemeSpec, TransitionEdge, TransitionGraph,
    TransitionKind,
};

/// No Stay command is waiting.
const STAY_NONE: u32 = 0;
/// [`MinstrelControls::request_stay`] is waiting.
const STAY_REQUEST: u32 = 1;
/// [`MinstrelControls::withdraw_stay`] is waiting.
const STAY_WITHDRAW: u32 = 2;

/// How the player answered a Stay or a withdrawal. The text of each is the code every host reports, and its
/// number is what a host without strings (the Web export, a C struct) reads. Neither changes; new answers take
/// new numbers. [`SceneCode`] continues the same numbers, so a host keeps one table for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u8)]
pub enum StayCode {
    /// No Stay has been answered yet.
    None = 0,
    /// The scene's next pass end is held: it plays once more from its top.
    Held = 1,
    /// The pending scene change was taken back, and the next pass end is held.
    HeldChangeCancelled = 2,
    /// The pending scene change was taken back. Nothing is held: this visit's Stay was already used.
    ChangeCancelled = 3,
    /// The held pass end was withdrawn and the Stay given back.
    Withdrawn = 4,
    /// Refused: a transition is playing. It completes.
    InTransition = 5,
    /// Refused: the scene change is committed, or the pass has ended.
    TooLate = 6,
    /// Refused: this visit's Stay was used on an earlier pass, and nothing is pending.
    Spent = 7,
    /// Refused: the next pass end is already held.
    AlreadyHeld = 8,
    /// Refused: nothing is held to withdraw.
    NotHeld = 9,
    /// Refused: the held pass end has been reached.
    Committed = 10,
    /// Refused: this player is not playing an interactive song.
    Unsupported = 11,
}

impl StayCode {
    const ALL: [StayCode; 12] = [
        StayCode::None,
        StayCode::Held,
        StayCode::HeldChangeCancelled,
        StayCode::ChangeCancelled,
        StayCode::Withdrawn,
        StayCode::InTransition,
        StayCode::TooLate,
        StayCode::Spent,
        StayCode::AlreadyHeld,
        StayCode::NotHeld,
        StayCode::Committed,
        StayCode::Unsupported,
    ];

    /// The code as every host reports it. Stable.
    pub fn as_str(self) -> &'static str {
        match self {
            StayCode::None => "NONE",
            StayCode::Held => "STAY_HELD",
            StayCode::HeldChangeCancelled => "STAY_HELD_CHANGE_CANCELLED",
            StayCode::ChangeCancelled => "STAY_CHANGE_CANCELLED",
            StayCode::Withdrawn => "STAY_WITHDRAWN",
            StayCode::InTransition => "STAY_IN_TRANSITION",
            StayCode::TooLate => "STAY_TOO_LATE",
            StayCode::Spent => "STAY_SPENT",
            StayCode::AlreadyHeld => "STAY_ALREADY_HELD",
            StayCode::NotHeld => "STAY_NOT_HELD",
            StayCode::Committed => "STAY_COMMITTED",
            StayCode::Unsupported => "UNSUPPORTED",
        }
    }

    /// The code as a number, 0 to 11 in the order the answers are declared. Stable.
    pub fn number(self) -> u32 {
        self as u32
    }

    /// The answer a number stands for. `None` for a number this player does not know.
    pub fn from_number(number: u32) -> Option<Self> {
        Self::ALL.get(number as usize).copied()
    }

    /// True when the Stay or the withdrawal was done.
    pub fn accepted(self) -> bool {
        matches!(
            self,
            StayCode::Held
                | StayCode::HeldChangeCancelled
                | StayCode::ChangeCancelled
                | StayCode::Withdrawn
        )
    }

    /// What a Stay did.
    fn from_stay(answer: Result<StayAccepted, StayRefusal>) -> Self {
        match answer {
            Ok(done) => match (done.cancelled, done.held_boundary) {
                (Some(_), Some(_)) => StayCode::HeldChangeCancelled,
                (Some(_), None) => StayCode::ChangeCancelled,
                (None, _) => StayCode::Held,
            },
            Err(refusal) => StayCode::from_refusal(refusal),
        }
    }

    /// What a withdrawal did.
    fn from_withdrawal(answer: Result<u64, StayRefusal>) -> Self {
        answer.map_or_else(StayCode::from_refusal, |_| StayCode::Withdrawn)
    }

    fn from_refusal(refusal: StayRefusal) -> Self {
        match refusal {
            StayRefusal::InTransition => StayCode::InTransition,
            StayRefusal::TooLate => StayCode::TooLate,
            StayRefusal::Spent => StayCode::Spent,
            StayRefusal::AlreadyHeld => StayCode::AlreadyHeld,
            StayRefusal::NotHeld => StayCode::NotHeld,
            StayRefusal::Committed => StayCode::Committed,
            // `StayRefusal` is open: a refusal this player does not know is still a refusal.
            _ => StayCode::Unsupported,
        }
    }
}

/// The player's latest answer to a Stay or a withdrawal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StayReport {
    /// Counts answers, from 1, wrapping after 16,777,215. It changes with every answer, so a caller that read
    /// it before asking knows when its own answer has arrived.
    pub serial: u32,
    /// The answer.
    pub code: StayCode,
}

/// How the player answered a request for a scene. Every request is answered: one the song cannot honour is
/// refused with its reason, never dropped. The numbers continue [`StayCode`]'s and share its `UNSUPPORTED`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u8)]
pub enum SceneCode {
    /// No scene request has been answered yet.
    None = 0,
    /// Refused: this player is not playing an interactive song.
    Unsupported = 11,
    /// The change is pending: the scene asked for comes at the playing scene's next boundary.
    Queued = 12,
    /// The scene asked for is the one playing: the pending change was taken back. Nothing is held.
    ChangeCancelled = 13,
    /// The scene asked for is the one playing and nothing was pending. Nothing changed.
    AlreadyPlaying = 14,
    /// Refused: the song has no such scene.
    Unknown = 15,
    /// Refused: the song has no join from the scene playing to the one asked for.
    NoJoin = 16,
    /// Refused: another scene change is committed.
    TooLate = 17,
    /// Refused: a transition is playing. It completes.
    InTransition = 18,
}

impl SceneCode {
    const ALL: [SceneCode; 9] = [
        SceneCode::None,
        SceneCode::Unsupported,
        SceneCode::Queued,
        SceneCode::ChangeCancelled,
        SceneCode::AlreadyPlaying,
        SceneCode::Unknown,
        SceneCode::NoJoin,
        SceneCode::TooLate,
        SceneCode::InTransition,
    ];

    /// The code as every host reports it. Stable.
    pub fn as_str(self) -> &'static str {
        match self {
            SceneCode::None => "NONE",
            SceneCode::Unsupported => "UNSUPPORTED",
            SceneCode::Queued => "SCENE_QUEUED",
            SceneCode::ChangeCancelled => "SCENE_CHANGE_CANCELLED",
            SceneCode::AlreadyPlaying => "SCENE_ALREADY_PLAYING",
            SceneCode::Unknown => "SCENE_UNKNOWN",
            SceneCode::NoJoin => "SCENE_NO_JOIN",
            SceneCode::TooLate => "SCENE_TOO_LATE",
            SceneCode::InTransition => "SCENE_IN_TRANSITION",
        }
    }

    /// The code as a number: 0, or 11 to 18. Stable.
    pub fn number(self) -> u32 {
        self as u32
    }

    /// The answer a number stands for. `None` for a number that is not a scene answer this player knows.
    pub fn from_number(number: u32) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|code| code.number() == number)
    }

    /// True when the request was honoured: the change is pending, or the scene asked for is the one playing.
    pub fn accepted(self) -> bool {
        matches!(
            self,
            SceneCode::Queued | SceneCode::ChangeCancelled | SceneCode::AlreadyPlaying
        )
    }

    fn from_answer(answer: Result<RequestAccepted, RequestRefusal>) -> Self {
        match answer {
            Ok(RequestAccepted::Queued { .. }) => SceneCode::Queued,
            Ok(RequestAccepted::ChangeCancelled { .. }) => SceneCode::ChangeCancelled,
            Ok(RequestAccepted::AlreadyPlaying) => SceneCode::AlreadyPlaying,
            Err(RequestRefusal::UnknownTheme) => SceneCode::Unknown,
            Err(RequestRefusal::NoJoin) => SceneCode::NoJoin,
            Err(RequestRefusal::TooLate) => SceneCode::TooLate,
            Err(RequestRefusal::InTransition) => SceneCode::InTransition,
            // `RequestRefusal` is open: a refusal this player does not know is still a refusal.
            Err(_) => SceneCode::Unsupported,
        }
    }
}

/// The player's latest answer to a request for a scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneReport {
    /// Counts answers, from 1, wrapping after 16,777,215, apart from [`StayReport::serial`]. It changes with
    /// every answer, so a caller that read it before asking knows when its own answer has arrived.
    pub serial: u32,
    /// The answer.
    pub code: SceneCode,
}

/// Everything the controls report about scenes and Stay, as of the end of one audio block. The five values
/// belong together: they are never a mix of two blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlSnapshot {
    /// The latest answer to a Stay or a withdrawal.
    pub stay: StayReport,
    /// The latest answer to a request for a scene.
    pub scene: SceneReport,
    /// Whether a Stay holds the next pass end.
    pub held: bool,
    /// The scene that is playing or being entered. `None` before the first block and outside interactive mode.
    pub current: Option<ThemeId>,
    /// The destination of the pending scene change.
    pub pending: Option<ThemeId>,
}

/// The report word that follows `word` and carries `code`: the serial in the upper 24 bits, the code's number
/// in the lower 8. The serial counts from 1 and wraps to 1, so 0 always means "no answer yet".
fn next_report(word: u32, code: u32) -> u32 {
    let serial = (word >> 8).wrapping_add(1) & 0x00FF_FFFF;
    (serial.max(1) << 8) | code
}

/// A theme as the controls store it (`u32::MAX` = none).
fn theme_word(theme: Option<ThemeId>) -> u32 {
    theme.map_or(u32::MAX, |theme| theme.0)
}

/// Errors returned when loading audio or configuring Minstrel.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlayerError {
    /// Failed to decode WAV/AIFF/QOA audio bytes.
    Decode(String),
    /// Audio clip has zero frames or zero channels.
    EmptyAudio,
    /// Invalid `.sasplay` interactive manifest or transition graph.
    Contract(String),
    /// A declared source timebase cannot represent this manifest on the runtime grid.
    Timebase(String),
}

impl fmt::Display for PlayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlayerError::Decode(msg) => write!(f, "audio decode error: {msg}"),
            PlayerError::EmptyAudio => write!(f, "audio clip has no frames or channels"),
            PlayerError::Contract(msg) => write!(f, "interactive contract error: {msg}"),
            PlayerError::Timebase(msg) => write!(f, "interactive timebase error: {msg}"),
        }
    }
}

impl std::error::Error for PlayerError {}

/// Decoded planar `f32` audio clip ready for lock-free playback.
#[derive(Clone, Debug)]
pub struct AudioClip {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Planar `f32` channels (1 or 2 channels).
    pub channels: Vec<Vec<f32>>,
    /// Total frames per channel.
    pub frames: usize,
}

impl AudioClip {
    /// Wraps already-decoded planar `f32` channels.
    pub fn from_planar(sample_rate: u32, channels: Vec<Vec<f32>>) -> Result<Self, PlayerError> {
        let frames = channels.first().map_or(0, Vec::len);
        if channels.is_empty() || frames == 0 || channels.iter().any(|c| c.len() != frames) {
            return Err(PlayerError::EmptyAudio);
        }
        Ok(Self {
            sample_rate,
            channels,
            frames,
        })
    }

    /// Decodes WAV, RF64, AIFF, or QOA bytes using `scriptorium-codec`.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, PlayerError> {
        if bytes.len() >= 4 && &bytes[0..4] == b"qoaf" {
            let decoded = qoa::decode_qoa(bytes).map_err(|e| PlayerError::Decode(e.to_string()))?;
            return Self::from_planar(decoded.header.sample_rate, decoded.channels);
        }
        let sound = decode_wav_aiff(bytes, 2).map_err(|e| PlayerError::Decode(e.to_string()))?;
        let mut channels = Vec::with_capacity(usize::from(sound.header.format.channels));
        for ch in 0..usize::from(sound.header.format.channels) {
            channels.push(sound.channel(ch).to_vec());
        }
        Self::from_planar(sound.header.format.sample_rate.round() as u32, channels)
    }

    #[inline]
    fn sample_stereo(&self, frame: usize) -> (f32, f32) {
        if frame >= self.frames {
            return (0.0, 0.0);
        }
        let l = self.channels[0][frame];
        let r = if self.channels.len() > 1 {
            self.channels[1][frame]
        } else {
            l
        };
        (l, r)
    }

    #[inline]
    fn sample_stereo_clamped(&self, idx: isize, looping: bool) -> (f32, f32) {
        if self.frames == 0 {
            return (0.0, 0.0);
        }
        let frame = if looping {
            idx.rem_euclid(self.frames as isize) as usize
        } else if idx <= 0 {
            0
        } else if (idx as usize) >= self.frames {
            self.frames - 1
        } else {
            idx as usize
        };
        self.sample_stereo(frame)
    }

    #[inline]
    fn sample_stereo_cubic(&self, pos: f64, looping: bool) -> (f32, f32) {
        if self.frames == 0 || (!looping && pos >= self.frames as f64) {
            return (0.0, 0.0);
        }
        let base = pos.floor();
        let frac = (pos - base) as f32;
        let idx = base as isize;
        if frac <= 1e-6 {
            return self.sample_stereo_clamped(idx, looping);
        }
        let (l0, r0) = self.sample_stereo_clamped(idx - 1, looping);
        let (l1, r1) = self.sample_stereo_clamped(idx, looping);
        let (l2, r2) = self.sample_stereo_clamped(idx + 1, looping);
        let (l3, r3) = self.sample_stereo_clamped(idx + 2, looping);
        (
            hermite4([l0, l1, l2, l3], frac),
            hermite4([r0, r1, r2, r3], frac),
        )
    }
}

#[inline]
fn hermite4(h: [f32; 4], t: f32) -> f32 {
    let c0 = h[1];
    let c1 = 0.5 * (h[2] - h[0]);
    let c2 = h[0] - 2.5 * h[1] + 2.0 * h[2] - 0.5 * h[3];
    let c3 = 0.5 * (h[3] - h[0]) + 1.5 * (h[1] - h[2]);
    ((c3 * t + c2) * t + c1) * t + c0
}

const SRC_PULL_FRAMES: usize = 64;

/// Allocation-free streaming 4-point Catmull-Rom resampler for adapting 48 kHz `.sasplay`
/// segments to arbitrary host sample rates (`8_000..=768_000` Hz).
struct StreamResampler {
    hist_l: [f32; 4],
    hist_r: [f32; 4],
    frac: f64,
    primed: bool,
    buf_l: [f32; SRC_PULL_FRAMES],
    buf_r: [f32; SRC_PULL_FRAMES],
    buf_pos: usize,
    buf_len: usize,
}

impl Default for StreamResampler {
    fn default() -> Self {
        Self {
            hist_l: [0.0; 4],
            hist_r: [0.0; 4],
            frac: 0.0,
            primed: false,
            buf_l: [0.0; SRC_PULL_FRAMES],
            buf_r: [0.0; SRC_PULL_FRAMES],
            buf_pos: 0,
            buf_len: 0,
        }
    }
}

impl StreamResampler {
    #[inline]
    fn pull_one(
        &mut self,
        player: &mut song::SongPlayer,
        controls: &MinstrelControls,
    ) -> (f32, f32) {
        if self.buf_pos >= self.buf_len {
            self.buf_l.fill(0.0);
            self.buf_r.fill(0.0);
            player.render(&mut self.buf_l, &mut self.buf_r, controls);
            self.buf_pos = 0;
            self.buf_len = SRC_PULL_FRAMES;
        }
        let s = (self.buf_l[self.buf_pos], self.buf_r[self.buf_pos]);
        self.buf_pos += 1;
        s
    }

    fn render(
        &mut self,
        player: &mut song::SongPlayer,
        controls: &MinstrelControls,
        source_rate: u32,
        host_rate: u32,
        left: &mut [f32],
        right: &mut [f32],
    ) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let step = f64::from(source_rate.max(1)) / f64::from(host_rate.max(1));
        if !self.primed {
            let s0 = self.pull_one(player, controls);
            let s1 = self.pull_one(player, controls);
            let s2 = self.pull_one(player, controls);
            self.hist_l = [s0.0, s0.0, s1.0, s2.0];
            self.hist_r = [s0.1, s0.1, s1.1, s2.1];
            self.frac = 0.0;
            self.primed = true;
        }
        for i in 0..frames {
            let t = self.frac as f32;
            left[i] = hermite4(self.hist_l, t);
            right[i] = hermite4(self.hist_r, t);
            self.frac += step;
            while self.frac >= 1.0 {
                self.frac -= 1.0;
                let next = self.pull_one(player, controls);
                self.hist_l = [self.hist_l[1], self.hist_l[2], self.hist_l[3], next.0];
                self.hist_r = [self.hist_r[1], self.hist_r[2], self.hist_r[3], next.1];
            }
        }
    }
}

/// Lock-free atomic meter snapshot shared between the audio thread and any UI/lock-screen thread.
#[derive(Debug, Default)]
pub struct MeterSnapshot {
    peak_bits: AtomicU32,
    rms_bits: AtomicU32,
}

impl MeterSnapshot {
    /// Reads the latest linear peak amplitude (`0.0..`).
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak_bits.load(Ordering::Relaxed))
    }

    /// Reads the latest linear RMS amplitude (`0.0..`).
    pub fn rms(&self) -> f32 {
        f32::from_bits(self.rms_bits.load(Ordering::Relaxed))
    }

    #[inline]
    fn store(&self, peak: f32, rms: f32) {
        self.peak_bits.store(peak.to_bits(), Ordering::Relaxed);
        self.rms_bits.store(rms.to_bits(), Ordering::Relaxed);
    }
}

/// Shared control state for Minstrel (lock-free across threads).
#[derive(Debug)]
pub struct MinstrelControls {
    /// Gain in dB (stored as `f32::to_bits`).
    gain_db_bits: AtomicU32,
    /// Whether playback is paused.
    paused: AtomicBool,
    /// Pending interactive transition target (`u32::MAX` = none).
    pending_theme: AtomicU32,
    /// Whether the end of the song was asked for and the audio thread has not seen it yet.
    finish: AtomicBool,
    /// Whether a [`song`] has ended.
    finished: AtomicBool,
    /// A Stay or a withdrawal waiting for the audio thread (`STAY_NONE` = none).
    stay_command: AtomicU32,
    /// Guards the five report values below: even while they are whole, odd while the audio thread writes them.
    report_guard: AtomicU32,
    /// The latest Stay answer: the serial in the upper 24 bits, the code's number in the lower 8.
    stay_report: AtomicU32,
    /// The latest scene answer, in the same form.
    scene_report: AtomicU32,
    /// The theme that is playing or being entered (`u32::MAX` = not an interactive song, or not started).
    current_theme: AtomicU32,
    /// The destination of the scene change that is pending (`u32::MAX` = none).
    pending_change: AtomicU32,
    /// Whether a Stay holds the next pass end.
    stay_held: AtomicBool,
    /// Live peak/RMS meters.
    pub meters: MeterSnapshot,
}

impl Default for MinstrelControls {
    fn default() -> Self {
        Self {
            gain_db_bits: AtomicU32::new(0.0f32.to_bits()),
            paused: AtomicBool::new(false),
            pending_theme: AtomicU32::new(u32::MAX),
            finish: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            stay_command: AtomicU32::new(STAY_NONE),
            report_guard: AtomicU32::new(0),
            stay_report: AtomicU32::new(0),
            scene_report: AtomicU32::new(0),
            current_theme: AtomicU32::new(u32::MAX),
            pending_change: AtomicU32::new(u32::MAX),
            stay_held: AtomicBool::new(false),
            meters: MeterSnapshot::default(),
        }
    }
}

impl MinstrelControls {
    /// Sets master output gain in decibels (`-100.0..=12.0`). A [`song`] is finished audio: it can be turned down, but
    /// above 0 dB it plays at its own level.
    pub fn set_gain_db(&self, db: f32) {
        self.gain_db_bits.store(db.to_bits(), Ordering::Relaxed);
    }

    /// Pauses or resumes playback.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Requests a bar/beat-quantized transition to `theme` (for interactive mode).
    ///
    /// The audio thread acts on it at the start of its next block and answers through
    /// [`MinstrelControls::snapshot`] (`scene`): the change is pending, or why it is not. Every request is
    /// answered. One request waits at a time: a second one made before the next block takes its place, and one
    /// answer is given. While playback is paused nothing is answered: the request waits for the next block
    /// that plays. (`ThemeId(u32::MAX)` is the empty request: it asks for nothing and is not answered.)
    pub fn request_theme(&self, theme: ThemeId) {
        self.pending_theme.store(theme.0, Ordering::Release);
    }

    /// Asks a [`song`] to end: it leaves the scene that sounds through its exit, then come the final silence and
    /// [`MinstrelControls::is_finished`]. It is answered like [`MinstrelControls::request_theme`], and a scene
    /// asked for in a later block takes it back.
    pub fn request_finish(&self) {
        self.finish.store(true, Ordering::Release);
    }

    /// Whether a [`song`] has ended, its final silence included.
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Stay: keep the scene that is playing at its next boundary.
    ///
    /// The audio thread acts on it at the start of its next block, after any scene request made in the same
    /// block, and answers through [`MinstrelControls::stay_report`]. A pending scene change is taken back if
    /// its own audio has not begun, and the scene's next pass end is held if this visit still has its Stay. A
    /// transition that is playing completes. While playback is paused nothing is answered and the serial does
    /// not move: the command waits for the next block that plays.
    pub fn request_stay(&self) {
        self.stay_command.store(STAY_REQUEST, Ordering::Release);
    }

    /// Withdraws a Stay's held pass end before it is reached. A scene change that the Stay took back does not
    /// return: ask for the scene again. Answered through [`MinstrelControls::stay_report`].
    pub fn withdraw_stay(&self) {
        self.stay_command.store(STAY_WITHDRAW, Ordering::Release);
    }

    /// Everything the controls report about scenes and Stay, read together: both latest answers, whether a
    /// pass end is held, the scene playing and the pending one, all as of the end of one audio block.
    ///
    /// Safe from any thread and never blocks the audio thread, which writes without waiting for readers. A
    /// reader that arrives while the audio thread is writing (a few stores, once per block in which something
    /// changed) reads again.
    pub fn snapshot(&self) -> ControlSnapshot {
        loop {
            let guard = self.report_guard.load(Ordering::SeqCst);
            if guard & 1 == 0 {
                let stay = self.stay_report.load(Ordering::SeqCst);
                let scene = self.scene_report.load(Ordering::SeqCst);
                let current = self.current_theme.load(Ordering::SeqCst);
                let pending = self.pending_change.load(Ordering::SeqCst);
                let held = self.stay_held.load(Ordering::SeqCst);
                // Unchanged guard: no write began since the first read, so the five values are one block's.
                if self.report_guard.load(Ordering::SeqCst) == guard {
                    return ControlSnapshot {
                        stay: StayReport {
                            serial: stay >> 8,
                            code: StayCode::from_number(stay & 0xFF).unwrap_or(StayCode::None),
                        },
                        scene: SceneReport {
                            serial: scene >> 8,
                            code: SceneCode::from_number(scene & 0xFF).unwrap_or(SceneCode::None),
                        },
                        held,
                        current: (current != u32::MAX).then_some(ThemeId(current)),
                        pending: (pending != u32::MAX).then_some(ThemeId(pending)),
                    };
                }
            }
            std::hint::spin_loop();
        }
    }

    /// The latest answer to a Stay or a withdrawal. One value of [`MinstrelControls::snapshot`].
    pub fn stay_report(&self) -> StayReport {
        self.snapshot().stay
    }

    /// The latest answer to a request for a scene. One value of [`MinstrelControls::snapshot`].
    pub fn scene_report(&self) -> SceneReport {
        self.snapshot().scene
    }

    /// Whether a Stay holds the next pass end, as of the last audio block.
    pub fn stay_held(&self) -> bool {
        self.snapshot().held
    }

    /// The scene that is playing or being entered, as of the last audio block. `None` before the first block
    /// and outside interactive mode.
    pub fn current_theme(&self) -> Option<ThemeId> {
        self.snapshot().current
    }

    /// The destination of the pending scene change, as of the last audio block.
    pub fn pending_change(&self) -> Option<ThemeId> {
        self.snapshot().pending
    }

    /// Audio thread only: publishes the state at the end of a block, with the answers given in it. Each answer
    /// takes the next serial of its kind. A block that changed nothing writes nothing.
    fn publish(
        &self,
        stay: Option<StayCode>,
        scene: Option<SceneCode>,
        current: Option<ThemeId>,
        pending: Option<ThemeId>,
        held: bool,
    ) {
        let old_stay = self.stay_report.load(Ordering::Relaxed);
        let old_scene = self.scene_report.load(Ordering::Relaxed);
        let new_stay = stay.map_or(old_stay, |code| next_report(old_stay, code.number()));
        let new_scene = scene.map_or(old_scene, |code| next_report(old_scene, code.number()));
        let current = theme_word(current);
        let pending = theme_word(pending);
        if new_stay == old_stay
            && new_scene == old_scene
            && self.current_theme.load(Ordering::Relaxed) == current
            && self.pending_change.load(Ordering::Relaxed) == pending
            && self.stay_held.load(Ordering::Relaxed) == held
        {
            return;
        }
        // Only this thread writes the guard. Odd from here to the last store: a reader that sees it, or sees
        // it change, reads again.
        let guard = self.report_guard.load(Ordering::Relaxed);
        self.report_guard
            .store(guard.wrapping_add(1), Ordering::SeqCst);
        self.stay_report.store(new_stay, Ordering::SeqCst);
        self.scene_report.store(new_scene, Ordering::SeqCst);
        self.current_theme.store(current, Ordering::SeqCst);
        self.pending_change.store(pending, Ordering::SeqCst);
        self.stay_held.store(held, Ordering::SeqCst);
        self.report_guard
            .store(guard.wrapping_add(2), Ordering::SeqCst);
    }
}

/// Lock-free per-stem mixer controls (mute, solo, linear gain).
#[derive(Debug)]
pub struct StemControl {
    mute: AtomicBool,
    solo: AtomicBool,
    gain_bits: AtomicU32,
}

impl Default for StemControl {
    fn default() -> Self {
        Self {
            mute: AtomicBool::new(false),
            solo: AtomicBool::new(false),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
        }
    }
}

impl StemControl {
    /// Mutes or unmutes this stem.
    pub fn set_mute(&self, muted: bool) {
        self.mute.store(muted, Ordering::Relaxed);
    }

    /// Solos or un-solos this stem.
    pub fn set_solo(&self, soloed: bool) {
        self.solo.store(soloed, Ordering::Relaxed);
    }

    /// Sets linear stem gain (`0.0..=2.0`).
    pub fn set_gain(&self, gain: f32) {
        self.gain_bits
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    fn is_muted(&self) -> bool {
        self.mute.load(Ordering::Relaxed)
    }

    #[inline]
    fn is_solo(&self) -> bool {
        self.solo.load(Ordering::Relaxed)
    }

    #[inline]
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }
}

/// A single stem track in a Stage 2 multi-stem arrangement.
#[derive(Clone, Debug)]
pub struct StemTrack {
    /// Decoded stereo/mono stem clip.
    pub clip: Arc<AudioClip>,
    /// Lock-free mixer controls for this stem.
    pub control: Arc<StemControl>,
}

/// Maps `SegmentRef`s to decoded `AudioClip`s for nonlinear playback.
#[derive(Clone, Debug, Default)]
pub struct SegmentBank {
    themes: BTreeMap<ThemeId, Arc<AudioClip>>,
    bridges: BTreeMap<BridgeId, Arc<AudioClip>>,
}

impl SegmentBank {
    /// Registers a theme audio clip.
    pub fn insert_theme(&mut self, id: ThemeId, clip: Arc<AudioClip>) {
        self.themes.insert(id, clip);
    }

    /// Registers a transition bridge audio clip.
    pub fn insert_bridge(&mut self, id: BridgeId, clip: Arc<AudioClip>) {
        self.bridges.insert(id, clip);
    }

    fn get(&self, seg: SegmentRef) -> Option<&Arc<AudioClip>> {
        match seg {
            SegmentRef::Theme(id) => self.themes.get(&id),
            SegmentRef::Bridge(id) => self.bridges.get(&id),
        }
    }
}

/// Maps `Procession` regions and lanes to decoded `AudioClip`s and `StemControl`s for timeline arrangement playback.
#[derive(Clone, Debug, Default)]
pub struct ArrangementBank {
    regions: BTreeMap<RegionId, Arc<AudioClip>>,
    lanes: BTreeMap<LaneId, Arc<StemControl>>,
}

impl ArrangementBank {
    /// Registers an audio clip for a `Procession` region ID.
    pub fn insert_region(&mut self, id: RegionId, clip: Arc<AudioClip>) {
        self.regions.insert(id, clip);
    }

    /// Registers mixer controls for a `Procession` lane ID.
    pub fn insert_lane(&mut self, id: LaneId, control: Arc<StemControl>) {
        self.lanes.insert(id, control);
    }
}

#[derive(Clone)]
struct ActiveArrangementRegion {
    lane: LaneId,
    region: RegionId,
    clip: Arc<AudioClip>,
    control: Option<Arc<StemControl>>,
    source_pos: usize,
    source_pos_frac: f64,
}

const MAX_INTERACTIVE_VOICES: usize = 64;

/// Push a voice into a preallocated pool without ever reallocating on the RT thread.
/// If the pool is full, expired voices (past `stop_frame + tail_frames`) are pruned first;
/// if still full, the earliest-stopped voice (or index 0 if none are stopped) is evicted.
fn push_bounded_voice(voices: &mut Vec<ActiveVoice>, voice: ActiveVoice, frame_cursor: u64) {
    if voices.len() == voices.capacity() {
        voices.retain(|v| {
            !v.stop_frame
                .is_some_and(|s| frame_cursor >= s + v.tail_frames)
        });
    }
    if voices.len() == voices.capacity() && !voices.is_empty() {
        let evict_idx = voices
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.stop_frame.map(|s| (i, s + v.tail_frames)))
            .min_by_key(|&(_, end)| end)
            .map_or(0, |(i, _)| i);
        voices.swap_remove(evict_idx);
    }
    if voices.len() < voices.capacity() {
        voices.push(voice);
    }
}

#[derive(Clone)]
struct ActiveVoice {
    segment: SegmentRef,
    clip: Arc<AudioClip>,
    start_frame: u64,
    source_offset: u64,
    stop_frame: Option<u64>,
    tail_frames: u64,
}

enum EngineMode {
    Linear {
        clip: Arc<AudioClip>,
        looping: bool,
        cursor: usize,
        frac_cursor: f64,
    },
    MultiStem {
        stems: Vec<StemTrack>,
        looping: bool,
        cursor: usize,
        frac_cursor: f64,
    },
    Interactive {
        director: Box<Director>,
        bank: SegmentBank,
        voices: Vec<ActiveVoice>,
        actions: Vec<DirectorAction>,
        frame_cursor: u64,
    },
    Arrangement {
        player: Box<ProcessionPlayer>,
        bank: ArrangementBank,
        active: Vec<ActiveArrangementRegion>,
        block_events: Vec<(u32, ProcessionBody)>,
        frame_cursor: u64,
    },
    Song(Box<song::SongPlayer>),
}

/// Optional master FX chain (`Cantrips` `Biquad` EQ/filter + `StereoDelay`) applied before the master limiter.
#[derive(Clone, Copy, Debug, Default)]
pub struct MasterFxConfig {
    /// Optional stereo-linked parametric EQ/filter applied per channel.
    pub biquad: Option<BiquadConfig>,
    /// Optional stereo feedback delay applied before master gain/limiter.
    pub delay: Option<DelayConfig>,
}

/// Audio-thread `aethergate::Process` for Minstrel.
pub struct MinstrelProcess {
    mode: EngineMode,
    controls: Arc<MinstrelControls>,
    host_rate: u32,
    song_resampler: Box<StreamResampler>,
    fx_config: MasterFxConfig,
    eq_l: Option<Biquad>,
    eq_r: Option<Biquad>,
    delay: Option<StereoDelay>,
    gain: Option<Gain>,
    limiter: Option<Limiter>,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl MinstrelProcess {
    pub(crate) fn with_mode(mode: EngineMode, controls: Arc<MinstrelControls>) -> Self {
        Self {
            mode,
            controls,
            host_rate: song::RATE,
            song_resampler: Box::default(),
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: vec![0.0; 128],
            scratch_r: vec![0.0; 128],
        }
    }

    /// Creates a Stage 1 simple audio player process.
    pub fn new_linear(
        clip: Arc<AudioClip>,
        looping: bool,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        let default_rate = clip.sample_rate.max(1);
        Self {
            mode: EngineMode::Linear {
                clip,
                looping,
                cursor: 0,
                frac_cursor: 0.0,
            },
            controls,
            host_rate: default_rate,
            song_resampler: Box::default(),
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: vec![0.0; 128],
            scratch_r: vec![0.0; 128],
        }
    }

    /// Creates a Stage 2 multi-stem audio player process with per-stem mute/solo/gain.
    pub fn new_multistem(
        stems: Vec<StemTrack>,
        looping: bool,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        let default_rate = stems
            .first()
            .map_or(song::RATE, |s| s.clip.sample_rate.max(1));
        Self {
            mode: EngineMode::MultiStem {
                stems,
                looping,
                cursor: 0,
                frac_cursor: 0.0,
            },
            controls,
            host_rate: default_rate,
            song_resampler: Box::default(),
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: vec![0.0; 128],
            scratch_r: vec![0.0; 128],
        }
    }

    /// Creates a Stage 3 nonlinear interactive/autonomous player process.
    pub fn new_interactive(
        graph: TransitionGraph,
        bank: SegmentBank,
        seed: u64,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        // One optional Stay adds a reprise: a visit to a scene has one. `with_stay_passes` changes it.
        let mut director = Director::new(graph, seed);
        director.set_stay_limit(1);
        Self {
            mode: EngineMode::Interactive {
                director: Box::new(director),
                bank,
                voices: Vec::with_capacity(MAX_INTERACTIVE_VOICES),
                actions: Vec::with_capacity(32),
                frame_cursor: 0,
            },
            controls,
            host_rate: song::RATE,
            song_resampler: Box::default(),
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: vec![0.0; 128],
            scratch_r: vec![0.0; 128],
        }
    }

    /// Sets how many Stays one visit to a scene may use (interactive mode; the default is one).
    pub fn with_stay_passes(mut self, passes: u32) -> Self {
        if let EngineMode::Interactive { director, .. } = &mut self.mode {
            director.set_stay_limit(passes);
        }
        self
    }

    /// Sets whether a request for a scene needs a join the song has (interactive mode). With `true`, a request
    /// from the scene playing to one it has no join to is refused with [`SceneCode::NoJoin`]. The default is
    /// `false`: such a pair is crossed with a short fade, as before.
    ///
    /// The song decides this, never the host, so two players play one song the same way: the engine turns it
    /// on when it opens a song whose joins are all authored, and a song of the older kind keeps its short
    /// fade. That is why it is not public.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_authored_joins_only(mut self, only: bool) -> Self {
        if let EngineMode::Interactive { director, .. } = &mut self.mode {
            director.set_authored_edges_only(only);
        }
        self
    }

    /// Creates a `Procession` timeline arrangement player process.
    pub fn new_arrangement(
        player: ProcessionPlayer,
        bank: ArrangementBank,
        controls: Arc<MinstrelControls>,
    ) -> Self {
        Self {
            mode: EngineMode::Arrangement {
                player: Box::new(player),
                bank,
                active: Vec::with_capacity(64),
                block_events: Vec::with_capacity(128),
                frame_cursor: 0,
            },
            controls,
            host_rate: song::RATE,
            song_resampler: Box::default(),
            fx_config: MasterFxConfig::default(),
            eq_l: None,
            eq_r: None,
            delay: None,
            gain: None,
            limiter: None,
            scratch_l: vec![0.0; 128],
            scratch_r: vec![0.0; 128],
        }
    }

    /// Configures optional master FX (`Biquad` + `StereoDelay`) allocated during `prepare()`.
    pub fn with_master_fx(mut self, fx: MasterFxConfig) -> Self {
        self.fx_config = fx;
        self
    }

    /// Parses and validates a `.sasplay` v1 JSON manifest, loads its assets via `load_asset`,
    /// and constructs an interactive [`MinstrelProcess`] ready for playback or offline export.
    pub fn from_sasplay_manifest(
        manifest_json: &str,
        rate: u32,
        seed: u64,
        controls: Arc<MinstrelControls>,
        load_asset: impl FnMut(&str) -> Result<Arc<AudioClip>, PlayerError>,
    ) -> Result<SasplayBundle, PlayerError> {
        Self::from_sasplay_manifest_with_ppq(
            manifest_json,
            PPQ as u32,
            rate,
            seed,
            controls,
            load_asset,
        )
    }

    /// Loads a validated manifest with the source ticks-per-quarter declared by the caller.
    ///
    /// Use this entry when the file or an independently verified admission record supplies
    /// the timebase. Frame-valued fields retain their original units. Tick positions must
    /// convert exactly to the runtime grid and fit its supported tick range.
    pub fn from_sasplay_manifest_with_ppq(
        manifest_json: &str,
        source_ppq: u32,
        rate: u32,
        seed: u64,
        controls: Arc<MinstrelControls>,
        mut load_asset: impl FnMut(&str) -> Result<Arc<AudioClip>, PlayerError>,
    ) -> Result<SasplayBundle, PlayerError> {
        let mut manifest = SasplayManifest::parse_and_validate(manifest_json)
            .map_err(|e| PlayerError::Contract(e.to_string()))?;
        let source_ppq = std::num::NonZeroU32::new(source_ppq)
            .ok_or_else(|| PlayerError::Timebase("source PPQ must be positive".into()))?;
        normalize_manifest_ticks(&mut manifest, source_ppq)?;

        let mut theme_ids = BTreeMap::new();
        for (idx, name) in manifest.themes.keys().enumerate() {
            theme_ids.insert(name.clone(), ThemeId((idx + 1) as u32));
        }
        let initial_id = *theme_ids
            .get(&manifest.initial_theme)
            .ok_or_else(|| PlayerError::Contract("missing initial theme".into()))?;

        let mut bank = SegmentBank::default();
        let mut theme_specs = Vec::with_capacity(manifest.themes.len());
        let mut theme_maps = BTreeMap::new();

        for (name, spec) in &manifest.themes {
            let id = theme_ids[name];
            let millibpm = (spec.bpm * 1000.0).round().max(1.0) as u32;
            let map = Arc::new(
                TempoMap::new(
                    rate,
                    &[TempoChange::new(0, millibpm)],
                    &[MeterChange::new(
                        0,
                        spec.meter.numerator as u16,
                        spec.meter.denominator as u16,
                    )],
                )
                .map_err(|e| PlayerError::Contract(format!("tempo map for '{name}': {e}")))?,
            );
            theme_maps.insert(id, Arc::clone(&map));

            let mut loaded_stems = Vec::with_capacity(spec.stems.len());
            for stem in &spec.stems {
                loaded_stems.push(load_asset(&stem.uri)?);
            }
            let combined = mix_theme_stems(rate, &loaded_stems)?;
            bank.insert_theme(id, combined);

            theme_specs.push(ThemeSpec {
                id,
                tempo_map: map,
                length_ticks: spec.length_ticks as i64,
                exit_cues: spec.exit_cues.iter().map(|&tick| tick as i64).collect(),
                post_exit_tail_frames: spec.post_exit_tail_frames,
                default_sync: map_sync_mode(spec.default_sync),
                autonomous: None,
            });
        }

        let mut bridge_specs = Vec::new();
        let mut edges = Vec::with_capacity(manifest.transitions.len());
        let mut next_bridge_id = 1u32;

        for edge in &manifest.transitions {
            let from = theme_ids[&edge.from];
            let to = theme_ids[&edge.to];
            let kind = match edge.kind {
                TransitionKindSpec::Bridge => {
                    let uri = edge
                        .bridge_uri
                        .as_deref()
                        .ok_or_else(|| PlayerError::Contract("missing bridgeUri".into()))?;
                    let bid = BridgeId(next_bridge_id);
                    next_bridge_id += 1;
                    bank.insert_bridge(bid, load_asset(uri)?);
                    bridge_specs.push(BridgeSpec {
                        id: bid,
                        tempo_map: Arc::clone(&theme_maps[&from]),
                        length_ticks: edge.length_ticks.unwrap_or(1) as i64,
                        pre_entry_ticks: edge.pre_entry_ticks as i64,
                        post_exit_tail_frames: 0,
                    });
                    TransitionKind::Bridge(bid)
                }
                TransitionKindSpec::Crossfade => TransitionKind::Crossfade {
                    crossfade_frames: edge.crossfade_frames,
                },
            };
            edges.push(TransitionEdge {
                from,
                to,
                sync: edge.sync.map(map_sync_mode),
                kind,
            });
        }

        let graph = TransitionGraph::new(initial_id, theme_specs, bridge_specs, edges, vec![])
            .map_err(|e| PlayerError::Contract(format!("transition graph: {e:?}")))?;

        Ok(SasplayBundle {
            process: Self::new_interactive(graph, bank, seed, controls),
            theme_ids,
        })
    }
}

/// Loaded `.sasplay` interactive bundle with resolved [`ThemeId`]s for triggering transitions.
pub struct SasplayBundle {
    /// Interactive audio process ready for [`aethergate`] or `aethergate-web`.
    pub process: MinstrelProcess,
    /// Mapping from manifest theme keys to numeric [`ThemeId`]s.
    pub theme_ids: BTreeMap<String, ThemeId>,
}

fn normalize_manifest_ticks(
    manifest: &mut SasplayManifest,
    source_ppq: std::num::NonZeroU32,
) -> Result<(), PlayerError> {
    for theme in manifest.themes.values_mut() {
        theme.length_ticks = runtime_ticks("theme lengthTicks", theme.length_ticks, source_ppq)?;
        for tick in &mut theme.exit_cues {
            *tick = runtime_ticks("exitCues", *tick, source_ppq)?;
        }
    }
    for edge in &mut manifest.transitions {
        if edge.kind == TransitionKindSpec::Bridge {
            if let Some(length) = &mut edge.length_ticks {
                *length = runtime_ticks("bridge lengthTicks", *length, source_ppq)?;
            }
            edge.pre_entry_ticks =
                runtime_ticks("preEntryTicks", edge.pre_entry_ticks, source_ppq)?;
        }
    }
    Ok(())
}

fn runtime_ticks(
    field: &'static str,
    source_ticks: u64,
    source_ppq: std::num::NonZeroU32,
) -> Result<u64, PlayerError> {
    let scaled = u128::from(source_ticks) * PPQ as u128;
    let divisor = u128::from(source_ppq.get());
    if !scaled.is_multiple_of(divisor) {
        return Err(PlayerError::Timebase(format!(
            "{field}: {source_ticks} ticks at {source_ppq} PPQ are inexact"
        )));
    }
    let ticks = i64::try_from(scaled / divisor)
        .map_err(|_| PlayerError::Timebase(format!("{field}: converted ticks exceed i64")))?;
    if ticks > MAX_TICKS {
        return Err(PlayerError::Timebase(format!(
            "{field}: converted ticks exceed the tempo-map range"
        )));
    }
    Ok(ticks as u64)
}

fn map_sync_mode(mode: SyncMode) -> SyncRule {
    match mode {
        SyncMode::Immediate => SyncRule::Immediate,
        SyncMode::Beat => SyncRule::Grid(Grid::Beat),
        SyncMode::Bar => SyncRule::Grid(Grid::Bar),
        SyncMode::ThemeEnd => SyncRule::ThemeEnd,
        SyncMode::NextCue => SyncRule::NextCue,
    }
}

fn mix_theme_stems(rate: u32, stems: &[Arc<AudioClip>]) -> Result<Arc<AudioClip>, PlayerError> {
    if stems.len() == 1 {
        return Ok(Arc::clone(&stems[0]));
    }
    let frames = stems.iter().map(|s| s.frames).max().unwrap_or(0);
    if frames == 0 {
        return Err(PlayerError::EmptyAudio);
    }
    let mut left = vec![0.0f32; frames];
    let mut right = vec![0.0f32; frames];
    for stem in stems {
        for i in 0..stem.frames {
            let (sl, sr) = stem.sample_stereo(i);
            left[i] += sl;
            right[i] += sr;
        }
    }
    Ok(Arc::new(AudioClip::from_planar(rate, vec![left, right])?))
}

impl Process for MinstrelProcess {
    fn prepare(&mut self, granted: &Granted) {
        let max_frames = (granted.max_frames_per_call as usize).max(128);
        self.configure_rate_and_capacity(granted.rate, max_frames);
    }

    fn process(&mut self, io: &mut Io<'_>) {
        self.render_interleaved(io.frames, io.channels, io.output);
    }
}

impl MinstrelProcess {
    /// Configures the host playback sample rate (`sample_rate` Hz) and internal scratch capacity
    /// for direct host-pull / game-engine mixer integration when not driven via `aethergate::Runner`.
    pub fn set_host_rate(&mut self, sample_rate: u32) {
        let cap = self.scratch_l.len().max(128);
        self.configure_rate_and_capacity(sample_rate, cap);
    }

    fn configure_rate_and_capacity(&mut self, sample_rate: u32, max_frames: usize) {
        self.host_rate = sample_rate.max(1);
        let biquad_rate = f64::from(self.host_rate.max(1_000));
        let fx_rate = self.host_rate.clamp(8_000, 192_000);
        self.eq_l = self
            .fx_config
            .biquad
            .map(|cfg| Biquad::new(biquad_rate, cfg));
        self.eq_r = self
            .fx_config
            .biquad
            .map(|cfg| Biquad::new(biquad_rate, cfg));
        self.delay = self
            .fx_config
            .delay
            .map(|cfg| StereoDelay::new(cfg.delay_samples.max(1), cfg));
        self.gain = Gain::new(fx_rate, 2, GainConfig::default()).ok();
        self.limiter = Limiter::new(fx_rate, 2, LimiterConfig::SAFETY).ok();
        self.scratch_l.resize(max_frames, 0.0);
        self.scratch_r.resize(max_frames, 0.0);
    }

    /// Renders `frames` of interleaved audio (`channels` per frame) into `output` with zero heap allocations,
    /// automatically slicing blocks larger than internal scratch capacity.
    pub fn render_interleaved(&mut self, frames: usize, channels: usize, output: &mut [f32]) {
        if self.controls.paused.load(Ordering::Relaxed) || frames == 0 {
            output.fill(0.0);
            self.controls.meters.store(0.0, 0.0);
            return;
        }

        let needed = frames.saturating_mul(channels);
        if channels > 0 && output.len() < needed {
            output.fill(0.0);
            return;
        }

        let cap = self.scratch_l.len().min(self.scratch_r.len()).max(1);
        let mut offset = 0;
        while offset < frames {
            let chunk = (frames - offset).min(cap);
            let out_slice = if channels == 0 {
                &mut [][..]
            } else {
                &mut output[offset * channels..(offset + chunk) * channels]
            };
            self.process_chunk(chunk, channels, out_slice);
            offset += chunk;
        }
    }

    fn process_chunk(&mut self, frames: usize, channels: usize, out_slice: &mut [f32]) {
        let host_rate = self.host_rate.max(1);
        let l = &mut self.scratch_l[..frames];
        let r = &mut self.scratch_r[..frames];
        l.fill(0.0);
        r.fill(0.0);

        // Only an interactive song has scenes to ask for or stay in: every other mode answers at once.
        if !matches!(
            self.mode,
            EngineMode::Interactive { .. } | EngineMode::Song(_)
        ) {
            let stay = (self.controls.stay_command.swap(STAY_NONE, Ordering::AcqRel) != STAY_NONE)
                .then_some(StayCode::Unsupported);
            let scene = (self.controls.pending_theme.swap(u32::MAX, Ordering::AcqRel) != u32::MAX)
                .then_some(SceneCode::Unsupported);
            if stay.is_some() || scene.is_some() {
                self.controls.publish(stay, scene, None, None, false);
            }
        }

        match &mut self.mode {
            EngineMode::Linear {
                clip,
                looping,
                cursor,
                frac_cursor,
            } => {
                if clip.sample_rate == 0 || clip.sample_rate == host_rate {
                    for i in 0..frames {
                        if *cursor >= clip.frames {
                            if *looping && clip.frames > 0 {
                                *cursor = 0;
                            } else {
                                break;
                            }
                        }
                        let (sl, sr) = clip.sample_stereo(*cursor);
                        l[i] = sl;
                        r[i] = sr;
                        *cursor += 1;
                    }
                    *frac_cursor = *cursor as f64;
                } else {
                    let step = f64::from(clip.sample_rate) / f64::from(host_rate);
                    let len_f = clip.frames as f64;
                    for i in 0..frames {
                        if *frac_cursor >= len_f {
                            if *looping && clip.frames > 0 {
                                *frac_cursor %= len_f;
                            } else {
                                break;
                            }
                        }
                        let (sl, sr) = clip.sample_stereo_cubic(*frac_cursor, *looping);
                        l[i] = sl;
                        r[i] = sr;
                        *frac_cursor += step;
                    }
                    *cursor = (*frac_cursor as usize).min(clip.frames);
                }
            }
            EngineMode::MultiStem {
                stems,
                looping,
                cursor,
                frac_cursor,
            } => {
                let all_native = stems
                    .iter()
                    .all(|s| s.clip.sample_rate == 0 || s.clip.sample_rate == host_rate);
                let any_solo = stems.iter().any(|s| s.control.is_solo());
                if all_native {
                    let max_frames = stems.iter().map(|s| s.clip.frames).max().unwrap_or(0);
                    for i in 0..frames {
                        if *cursor >= max_frames {
                            if *looping && max_frames > 0 {
                                *cursor = 0;
                            } else {
                                break;
                            }
                        }
                        let mut sum_l = 0.0f32;
                        let mut sum_r = 0.0f32;
                        for stem in stems.iter() {
                            let active = if any_solo {
                                stem.control.is_solo()
                            } else {
                                !stem.control.is_muted()
                            };
                            if active {
                                let g = stem.control.gain();
                                let (sl, sr) = stem.clip.sample_stereo(*cursor);
                                sum_l += sl * g;
                                sum_r += sr * g;
                            }
                        }
                        l[i] = sum_l;
                        r[i] = sum_r;
                        *cursor += 1;
                    }
                    *frac_cursor = *cursor as f64;
                } else {
                    let max_host_frames = stems
                        .iter()
                        .map(|s| {
                            let sr = s.clip.sample_rate.max(1) as f64;
                            (s.clip.frames as f64) * (host_rate as f64 / sr)
                        })
                        .fold(0.0f64, f64::max);
                    for i in 0..frames {
                        if *frac_cursor >= max_host_frames {
                            if *looping && max_host_frames > 0.0 {
                                *frac_cursor %= max_host_frames;
                            } else {
                                break;
                            }
                        }
                        let mut sum_l = 0.0f32;
                        let mut sum_r = 0.0f32;
                        for stem in stems.iter() {
                            let active = if any_solo {
                                stem.control.is_solo()
                            } else {
                                !stem.control.is_muted()
                            };
                            if active {
                                let g = stem.control.gain();
                                let sr = stem.clip.sample_rate.max(1) as f64;
                                let src_pos = *frac_cursor * (sr / host_rate as f64);
                                let (sl, sr_s) = stem.clip.sample_stereo_cubic(src_pos, *looping);
                                sum_l += sl * g;
                                sum_r += sr_s * g;
                            }
                        }
                        l[i] = sum_l;
                        r[i] = sum_r;
                        *frac_cursor += 1.0;
                    }
                    *cursor = *frac_cursor as usize;
                }
            }
            EngineMode::Interactive {
                director,
                bank,
                voices,
                actions,
                frame_cursor,
            } => {
                // Nothing of this block has been rendered yet: `frame_cursor` is the first frame that can
                // still change. Every request is answered; the answers go out with this block's state.
                let target = self.controls.pending_theme.swap(u32::MAX, Ordering::AcqRel);
                let scene_answer = (target != u32::MAX).then(|| {
                    SceneCode::from_answer(director.request(ThemeId(target), *frame_cursor))
                });
                // After the scene request, so that a Stay asked for in the same block takes it back.
                let stay_answer = match self.controls.stay_command.swap(STAY_NONE, Ordering::AcqRel)
                {
                    STAY_NONE => None,
                    STAY_REQUEST => Some(StayCode::from_stay(director.stay(*frame_cursor))),
                    _ => Some(StayCode::from_withdrawal(
                        director.withdraw_stay(*frame_cursor),
                    )),
                };
                actions.clear();
                let block_end = *frame_cursor + frames as u64;
                director.advance_to(block_end, actions);

                for act in actions.drain(..) {
                    match act {
                        DirectorAction::StartSegment {
                            segment,
                            at_frame,
                            source_offset_frames,
                        } => {
                            if let Some(clip) = bank.get(segment) {
                                push_bounded_voice(
                                    voices,
                                    ActiveVoice {
                                        segment,
                                        clip: Arc::clone(clip),
                                        start_frame: at_frame,
                                        source_offset: source_offset_frames,
                                        stop_frame: None,
                                        tail_frames: 0,
                                    },
                                    *frame_cursor,
                                );
                            }
                        }
                        DirectorAction::StopSegment {
                            segment,
                            at_frame,
                            tail_frames,
                        } => {
                            for v in voices.iter_mut() {
                                if v.segment == segment && v.stop_frame.is_none() {
                                    v.stop_frame = Some(at_frame);
                                    v.tail_frames = tail_frames;
                                }
                            }
                        }
                        DirectorAction::SetMacroParam { .. } | _ => {}
                    }
                }

                for i in 0..frames {
                    let f = *frame_cursor + i as u64;
                    let mut sum_l = 0.0f32;
                    let mut sum_r = 0.0f32;
                    for v in voices.iter() {
                        if f < v.start_frame {
                            continue;
                        }
                        let mut env = 1.0f32;
                        if let Some(stop) = v.stop_frame
                            && f >= stop
                        {
                            if v.tail_frames == 0 || f >= stop + v.tail_frames {
                                continue;
                            }
                            let elapsed = (f - stop) as f32;
                            env = (1.0 - elapsed / v.tail_frames as f32).clamp(0.0, 1.0);
                        }
                        let clip_pos = (v.source_offset + (f - v.start_frame)) as usize;
                        let (sl, sr) = v.clip.sample_stereo(clip_pos);
                        sum_l += sl * env;
                        sum_r += sr * env;
                    }
                    l[i] = sum_l;
                    r[i] = sum_r;
                }

                voices.retain(|v| match v.stop_frame {
                    Some(stop) => block_end < stop + v.tail_frames,
                    None => true,
                });
                *frame_cursor = block_end;

                // What the controls report, as of this block's end, with the answers given in it.
                let now = director.snapshot();
                self.controls.publish(
                    stay_answer,
                    scene_answer,
                    Some(now.current_theme),
                    now.pending_theme,
                    now.held_boundary.is_some(),
                );
            }
            EngineMode::Arrangement {
                player,
                bank,
                active,
                block_events,
                frame_cursor,
            } => {
                block_events.clear();
                player.render(*frame_cursor, frames as u32, &mut |offset, ev| {
                    block_events.push((offset, ev.body));
                });

                let mut ev_idx = 0usize;
                let any_solo = bank.lanes.values().any(|c| c.is_solo());
                for i in 0..frames {
                    let sample_off = i as u32;
                    while ev_idx < block_events.len() && block_events[ev_idx].0 <= sample_off {
                        match block_events[ev_idx].1 {
                            ProcessionBody::RegionStart {
                                lane,
                                region,
                                source: SourcePos::Frame(sf),
                                ..
                            } => {
                                if let Some(clip) = bank.regions.get(&region) {
                                    active.retain(|r| !(r.lane == lane && r.region == region));
                                    let frac = sf.whole as f64 + (sf.frac as f64 / 4_294_967_296.0);
                                    active.push(ActiveArrangementRegion {
                                        lane,
                                        region,
                                        clip: Arc::clone(clip),
                                        control: bank.lanes.get(&lane).cloned(),
                                        source_pos: sf.whole as usize,
                                        source_pos_frac: frac,
                                    });
                                }
                            }
                            ProcessionBody::LoopWrap {
                                lane,
                                region,
                                source: SourcePos::Frame(sf),
                            } => {
                                let frac = sf.whole as f64 + (sf.frac as f64 / 4_294_967_296.0);
                                for r in active.iter_mut() {
                                    if r.lane == lane && r.region == region {
                                        r.source_pos = sf.whole as usize;
                                        r.source_pos_frac = frac;
                                    }
                                }
                            }
                            ProcessionBody::RegionStop { lane, region, .. } => {
                                active.retain(|r| !(r.lane == lane && r.region == region));
                            }
                            _ => {}
                        }
                        ev_idx += 1;
                    }

                    let mut sum_l = 0.0f32;
                    let mut sum_r = 0.0f32;
                    for r in active.iter_mut() {
                        let (active_lane, g) = match &r.control {
                            Some(ctrl) => {
                                let enabled = if any_solo {
                                    ctrl.is_solo()
                                } else {
                                    !ctrl.is_muted()
                                };
                                (enabled, ctrl.gain())
                            }
                            None => (!any_solo, 1.0),
                        };
                        let native =
                            r.clip.sample_rate == 0 || r.clip.sample_rate == host_rate;
                        if active_lane {
                            let (sl, sr) = if native {
                                r.clip.sample_stereo(r.source_pos)
                            } else {
                                r.clip.sample_stereo_cubic(r.source_pos_frac, false)
                            };
                            sum_l += sl * g;
                            sum_r += sr * g;
                        }
                        r.source_pos += 1;
                        let step = if native {
                            1.0
                        } else {
                            f64::from(r.clip.sample_rate) / f64::from(host_rate)
                        };
                        r.source_pos_frac += step;
                    }
                    l[i] = sum_l;
                    r[i] = sum_r;
                }
                *frame_cursor += frames as u64;
            }
            EngineMode::Song(player) => {
                if host_rate == song::RATE {
                    player.render(l, r, &self.controls);
                } else {
                    self.song_resampler.render(
                        player,
                        &self.controls,
                        song::RATE,
                        host_rate,
                        l,
                        r,
                    );
                }
            }
        }

        if let Some(eq_l) = &mut self.eq_l {
            eq_l.process_block(l);
        }
        if let Some(eq_r) = &mut self.eq_r {
            eq_r.process_block(r);
        }
        if let Some(delay) = &mut self.delay {
            for i in 0..frames {
                let (dl, dr) = delay.process_sample(l[i], r[i]);
                l[i] = dl;
                r[i] = dr;
            }
        }

        // A song is finished audio. It is never turned up, so it needs no limiter, and at 0 dB every sample stays as it is.
        let finished_audio = matches!(self.mode, EngineMode::Song(_));
        let mut gain_db = f32::from_bits(self.controls.gain_db_bits.load(Ordering::Relaxed));
        if finished_audio {
            gain_db = gain_db.min(0.0);
        }
        if let Some(gain) = &mut self.gain {
            gain.set_level_db(gain_db);
            let _ = gain.process(&mut [l, r]);
        }
        if let Some(limiter) = self.limiter.as_mut().filter(|_| !finished_audio) {
            let _ = limiter.process(&mut [l, r]);
        }

        let (pl, msl) = peak_and_mean_square(l);
        let (pr, msr) = peak_and_mean_square(r);
        self.controls
            .meters
            .store(pl.max(pr), ((msl + msr) * 0.5).sqrt());

        match channels {
            0 => {}
            1 => {
                for i in 0..frames {
                    out_slice[i] = 0.5 * (l[i] + r[i]);
                }
            }
            2 => {
                for i in 0..frames {
                    let base = i * 2;
                    out_slice[base] = l[i];
                    out_slice[base + 1] = r[i];
                }
            }
            ch => {
                for i in 0..frames {
                    let base = i * ch;
                    out_slice[base] = l[i];
                    out_slice[base + 1] = r[i];
                    out_slice[base + 2..base + ch].fill(0.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use aethergate::Offline;
    use aethergate_web::WebRunner;
    use orrery_time::{Grid, MeterChange, PPQ, TempoChange, TempoMap};
    use wayfinder::{BridgeSpec, SyncRule, ThemeSpec, TransitionEdge, TransitionKind};

    use super::*;

    #[test]
    fn simple_qoa_playback_and_web_runner_quantum() {
        let rate = 48_000u32;
        let samples: Vec<f32> = (0..4_096)
            .map(|i| 0.5 * (i as f32 * 440.0 / rate as f32 * std::f32::consts::TAU).sin())
            .collect();
        let qoa_bytes = qoa::encode_qoa(&[&samples, &samples], rate).unwrap();
        let clip = Arc::new(AudioClip::decode_bytes(&qoa_bytes).unwrap());

        let controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_linear(clip, true, Arc::clone(&controls));

        // Render via WebRunner (128-frame AudioWorklet quantum)
        let mut web = WebRunner::new(Box::new(proc), rate, 2, 128);
        assert_eq!(web.render_quantum(128), 128);
        assert!(controls.meters.peak() > 0.05);
        assert!(
            web.planar_out_channel(0, 128)
                .unwrap()
                .iter()
                .any(|&s| s.abs() > 0.05)
        );
    }

    #[test]
    fn interactive_three_theme_qoa_offline_render() {
        let rate = 48_000u32;
        let map = Arc::new(
            TempoMap::new(
                rate,
                &[TempoChange::new(0, 120_000)],
                &[MeterChange::new(0, 4, 4)],
            )
            .unwrap(),
        );
        // 1 bar = 96_000 frames at 120 bpm / 48 kHz
        let one_bar_ticks = 4 * PPQ;
        let tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.3 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };

        let mut bank = SegmentBank::default();
        bank.insert_theme(ThemeId(1), tone(220.0, 96_000));
        bank.insert_theme(ThemeId(2), tone(330.0, 96_000));
        bank.insert_bridge(BridgeId(10), tone(440.0, 48_000));

        let graph = TransitionGraph::new(
            ThemeId(1),
            vec![
                ThemeSpec {
                    id: ThemeId(1),
                    tempo_map: map.clone(),
                    length_ticks: one_bar_ticks,
                    exit_cues: vec![],
                    post_exit_tail_frames: 4_800,
                    default_sync: SyncRule::Grid(Grid::Bar),
                    autonomous: None,
                },
                ThemeSpec {
                    id: ThemeId(2),
                    tempo_map: map.clone(),
                    length_ticks: one_bar_ticks,
                    exit_cues: vec![],
                    post_exit_tail_frames: 4_800,
                    default_sync: SyncRule::Grid(Grid::Bar),
                    autonomous: None,
                },
            ],
            vec![BridgeSpec {
                id: BridgeId(10),
                tempo_map: map,
                length_ticks: 2 * PPQ,
                pre_entry_ticks: 0,
                post_exit_tail_frames: 2_400,
            }],
            vec![TransitionEdge {
                from: ThemeId(1),
                to: ThemeId(2),
                sync: None,
                kind: TransitionKind::Bridge(BridgeId(10)),
            }],
            vec![],
        )
        .unwrap();

        let controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_interactive(graph, bank, 1, Arc::clone(&controls));
        let mut offline = Offline::new(rate, 2, 512, Box::new(proc));

        // Request transition to Theme 2 mid-bar, render 3 seconds
        controls.request_theme(ThemeId(2));
        let mut block = vec![0.0f32; 2 * 512];
        let mut max_peak = 0.0f32;
        for _ in 0..(3 * rate / 512) {
            offline.render(&mut block);
            for &s in &block {
                max_peak = max_peak.max(s.abs());
            }
        }
        assert!(
            max_peak > 0.1 && max_peak <= 0.72,
            "safety limiter ceiling held: {max_peak}"
        );
    }

    #[test]
    fn multistem_8_qoa_stems_mute_solo_and_safety_limiter_parity() {
        let rate = 48_000u32;
        let len = 4_096usize;
        let make_stem = |freq: f32| -> StemTrack {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.45 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            StemTrack {
                clip: Arc::new(AudioClip::decode_bytes(&encoded).unwrap()),
                control: Arc::new(StemControl::default()),
            }
        };

        let stems: Vec<StemTrack> = [55.0, 110.0, 220.0, 330.0, 440.0, 554.37, 659.25, 880.0]
            .into_iter()
            .map(make_stem)
            .collect();

        // 1. Solo stem 0 -> mute/unsolo behaves deterministically across 128-frame vs 512-frame
        stems[0].control.set_solo(true);
        let ctrl_a = Arc::new(MinstrelControls::default());
        let mut web = WebRunner::new(
            Box::new(MinstrelProcess::new_multistem(
                stems.clone(),
                true,
                Arc::clone(&ctrl_a),
            )),
            rate,
            2,
            128,
        );
        let mut out_a = Vec::new();
        for _ in 0..8 {
            assert_eq!(web.render_quantum(128), 128);
            out_a.extend_from_slice(web.planar_out_channel(0, 128).unwrap());
        }

        let ctrl_b = Arc::new(MinstrelControls::default());
        let mut offline = Offline::new(
            rate,
            2,
            512,
            Box::new(MinstrelProcess::new_multistem(
                stems.clone(),
                true,
                Arc::clone(&ctrl_b),
            )),
        );
        let mut out_b = Vec::new();
        let mut block = vec![0.0f32; 2 * 512];
        for _ in 0..2 {
            offline.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                out_b.push(frame[0]);
            }
        }
        assert_eq!(
            out_a, out_b,
            "8-stem solo output must match across 128 vs 512"
        );

        // 2. Un-solo all 8 stems at full scale -> safety limiter ceiling holds <= 0.72
        stems[0].control.set_solo(false);
        stems[1].control.set_mute(true);
        let mut max_peak = 0.0f32;
        for _ in 0..16 {
            offline.render(&mut block);
            for &s in &block {
                max_peak = max_peak.max(s.abs());
            }
        }
        assert!(
            max_peak > 0.2 && max_peak <= 0.72,
            "8-stem sum must stay within safety limiter ceiling: {max_peak}"
        );
    }

    #[test]
    fn procession_timeline_arrangement_export_and_parity() {
        use procession::{
            AudioId, AudioSource, Caps, Config as ProcConfig, Lane, LaneKind, PPQ as PROC_PPQ,
            Plan, PlayerCaps, Region, Sequencer, Source, TestMap, Timeline, Window,
        };

        let rate = 48_000u32;
        let encode_tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.45 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };

        // 1 bar at 120 bpm / 48 kHz = 96_000 frames.
        // Lane 1 plays a 96_000-frame clip across the full bar (0..4*PPQ).
        // Lane 2 enters at beat 3 (2*PPQ..4*PPQ = frames 48_000..96_000) with a 24_000-frame clip looped.
        let clip1 = encode_tone(220.0, 96_000);
        let clip2 = encode_tone(440.0, 24_000);

        let lane1 = LaneId(1);
        let lane2 = LaneId(2);
        let reg1 = RegionId(1);
        let reg2 = RegionId(2);
        let aud1 = AudioId(1);
        let aud2 = AudioId(2);

        let timeline = Timeline {
            lanes: vec![
                Lane::new(lane1, LaneKind::Audio).with_region(Region::new(
                    reg1,
                    0,
                    4 * PROC_PPQ,
                    Source::Audio {
                        id: aud1,
                        window: Window::at(0),
                    },
                )),
                Lane::new(lane2, LaneKind::Audio).with_region(Region::new(
                    reg2,
                    2 * PROC_PPQ,
                    2 * PROC_PPQ,
                    Source::Audio {
                        id: aud2,
                        window: Window::looped(0, 0, 24_000),
                    },
                )),
            ],
            sources: vec![
                AudioSource {
                    id: aud1,
                    frames: 96_000,
                    sample_rate: rate,
                },
                AudioSource {
                    id: aud2,
                    frames: 24_000,
                    sample_rate: rate,
                },
            ],
            ..Timeline::default()
        };

        let proc_cfg = ProcConfig::defaults(rate, 512, Caps::fitting(&timeline));
        let map = Arc::new(TestMap::new(rate, 120_000));
        let mut seq = Sequencer::new(proc_cfg, map).unwrap();
        seq.set_timeline(&timeline, 0).unwrap();
        seq.play(0).unwrap();

        let p_caps = PlayerCaps {
            queued_events: 256,
            held_notes: 16,
            lanes: 4,
        };
        let mut player_a = ProcessionPlayer::new(p_caps);
        let mut player_b = ProcessionPlayer::new(p_caps);
        let mut player_muted = ProcessionPlayer::new(p_caps);

        let mut plan = Plan::with_capacity(256);
        loop {
            plan.clear();
            let compiled = seq.compile(96_000, &mut plan).unwrap();
            for &ev in plan.events() {
                player_a.push(ev).unwrap();
                player_b.push(ev).unwrap();
                player_muted.push(ev).unwrap();
            }
            if compiled.complete {
                break;
            }
        }

        let make_bank = |mute_lane1: bool| {
            let mut bank = ArrangementBank::default();
            bank.insert_region(reg1, Arc::clone(&clip1));
            bank.insert_region(reg2, Arc::clone(&clip2));
            let c1 = Arc::new(StemControl::default());
            c1.set_mute(mute_lane1);
            bank.insert_lane(lane1, c1);
            bank.insert_lane(lane2, Arc::new(StemControl::default()));
            bank
        };

        // 1. Export via Offline (512-frame blocks) vs WebRunner (128-frame quantums) -> bit-identical parity
        let total_frames = 96_000usize;
        let mut offline = Offline::new(
            rate,
            2,
            512,
            Box::new(MinstrelProcess::new_arrangement(
                player_a,
                make_bank(false),
                Arc::new(MinstrelControls::default()),
            )),
        );
        let mut export_offline = Vec::with_capacity(total_frames);
        let mut block = vec![0.0f32; 2 * 512];
        for _ in 0..(total_frames / 512) {
            offline.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                export_offline.push(frame[0]);
            }
        }

        let mut web = WebRunner::new(
            Box::new(MinstrelProcess::new_arrangement(
                player_b,
                make_bank(false),
                Arc::new(MinstrelControls::default()),
            )),
            rate,
            2,
            128,
        );
        let mut export_web = Vec::with_capacity(total_frames);
        for _ in 0..(total_frames / 128) {
            assert_eq!(web.render_quantum(128), 128);
            export_web.extend_from_slice(web.planar_out_channel(0, 128).unwrap());
        }

        let rendered = export_offline.len().min(export_web.len());
        assert_eq!(
            export_offline[..rendered],
            export_web[..rendered],
            "Procession arrangement export must match between Offline (512) and WebRunner (128)"
        );
        let max_peak = export_offline
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_peak > 0.2 && max_peak <= 0.72,
            "arrangement export must stay within safety limiter ceiling: {max_peak}"
        );

        // 2. Mute Lane 1 -> first half (frames 0..48_000) must be silent; beat 3..4 (48_000..rendered) non-silent
        let mut offline_muted = Offline::new(
            rate,
            2,
            512,
            Box::new(MinstrelProcess::new_arrangement(
                player_muted,
                make_bank(true),
                Arc::new(MinstrelControls::default()),
            )),
        );
        let mut muted_out = Vec::with_capacity(rendered);
        for _ in 0..(rendered / 512) {
            offline_muted.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                muted_out.push(frame[0]);
            }
        }
        assert!(
            muted_out[..47_000].iter().all(|&s| s == 0.0),
            "muted Lane 1 must produce exact silence before Lane 2 enters at frame 48_000"
        );
        assert!(
            muted_out[48_500..rendered].iter().any(|&s| s.abs() > 0.1),
            "Lane 2 looped region must sound from beat 3 to bar end"
        );
    }

    #[test]
    fn sasplay_manifest_loads_and_renders_interactive_bundle() {
        let rate = 48_000u32;
        let encode_tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.3 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };

        let explore_drums = encode_tone(110.0, 96_000);
        let explore_pad = encode_tone(220.0, 96_000);
        let boss_lead = encode_tone(330.0, 96_000);
        let bridge_hit = encode_tone(440.0, 48_000);

        let manifest_json = format!(
            r#"{{
                "contractVersion": "0.1.0-draft",
                "title": "Sasplay Interactive Test",
                "initialTheme": "explore",
                "containerLayout": "loose-files",
                "themes": {{
                    "explore": {{
                        "bpm": 120.0,
                        "meter": {{ "numerator": 4, "denominator": 4 }},
                        "lengthTicks": {},
                        "postExitTailFrames": 4800,
                        "defaultSync": "bar",
                        "stems": [
                            {{ "id": "drums", "role": "drums", "uri": "explore/drums.qoa", "codec": "qoa" }},
                            {{ "id": "pad", "role": "pad", "uri": "explore/pad.qoa", "codec": "qoa" }}
                        ]
                    }},
                    "boss": {{
                        "bpm": 120.0,
                        "meter": {{ "numerator": 4, "denominator": 4 }},
                        "lengthTicks": {},
                        "postExitTailFrames": 4800,
                        "defaultSync": "bar",
                        "stems": [
                            {{ "id": "lead", "role": "lead", "uri": "boss/lead.qoa", "codec": "qoa" }}
                        ]
                    }}
                }},
                "transitions": [
                    {{
                        "from": "explore",
                        "to": "boss",
                        "kind": "bridge",
                        "bridgeUri": "bridges/to_boss.qoa",
                        "lengthTicks": {}
                    }}
                ]
            }}"#,
            4 * PPQ,
            4 * PPQ,
            2 * PPQ,
        );

        let controls = Arc::new(MinstrelControls::default());
        let bundle = MinstrelProcess::from_sasplay_manifest(
            &manifest_json,
            rate,
            42,
            Arc::clone(&controls),
            |uri| match uri {
                "explore/drums.qoa" => Ok(Arc::clone(&explore_drums)),
                "explore/pad.qoa" => Ok(Arc::clone(&explore_pad)),
                "boss/lead.qoa" => Ok(Arc::clone(&boss_lead)),
                "bridges/to_boss.qoa" => Ok(Arc::clone(&bridge_hit)),
                other => Err(PlayerError::Decode(format!("unknown asset {other}"))),
            },
        )
        .expect("valid .sasplay manifest");

        let boss_id = bundle.theme_ids["boss"];
        let mut offline = Offline::new(rate, 2, 512, Box::new(bundle.process));
        controls.request_theme(boss_id);

        let mut block = vec![0.0f32; 2 * 512];
        let mut max_peak = 0.0f32;
        for _ in 0..(3 * rate / 512) {
            offline.render(&mut block);
            for &s in &block {
                max_peak = max_peak.max(s.abs());
            }
        }
        assert!(
            max_peak > 0.1 && max_peak <= 0.72,
            "sasplay interactive bundle must render within safety limiter ceiling: {max_peak}"
        );
    }

    #[test]
    fn master_fx_biquad_and_delay_parity_and_safety_limiter() {
        use cantrips::biquad::BiquadMode;

        let rate = 48_000u32;
        let samples: Vec<f32> = (0..4_096)
            .map(|i| 0.8 * (i as f32 * 440.0 / rate as f32 * std::f32::consts::TAU).sin())
            .collect();
        let qoa_bytes = qoa::encode_qoa(&[&samples, &samples], rate).unwrap();
        let clip = Arc::new(AudioClip::decode_bytes(&qoa_bytes).unwrap());

        let fx = MasterFxConfig {
            biquad: Some(BiquadConfig {
                mode: BiquadMode::LowPass,
                freq_hz: 4_000.0,
                q: core::f64::consts::FRAC_1_SQRT_2,
            }),
            delay: Some(DelayConfig {
                delay_samples: 64,
                feedback: 0.35,
                damping: 0.25,
                mix: 0.3,
            }),
        };

        let mut web = WebRunner::new(
            Box::new(
                MinstrelProcess::new_linear(
                    Arc::clone(&clip),
                    true,
                    Arc::new(MinstrelControls::default()),
                )
                .with_master_fx(fx),
            ),
            rate,
            2,
            128,
        );
        let mut out_web = Vec::with_capacity(2_048);
        for _ in 0..16 {
            assert_eq!(web.render_quantum(128), 128);
            out_web.extend_from_slice(web.planar_out_channel(0, 128).unwrap());
        }

        let mut offline = Offline::new(
            rate,
            2,
            512,
            Box::new(
                MinstrelProcess::new_linear(clip, true, Arc::new(MinstrelControls::default()))
                    .with_master_fx(fx),
            ),
        );
        let mut out_off = Vec::with_capacity(2_048);
        let mut block = vec![0.0f32; 2 * 512];
        for _ in 0..4 {
            offline.render(&mut block);
            for frame in block.as_chunks::<2>().0 {
                out_off.push(frame[0]);
            }
        }

        assert_eq!(
            out_web, out_off,
            "master Biquad + StereoDelay FX must match across WebRunner (128) and Offline (512)"
        );
        let max_peak = out_off.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_peak > 0.2 && max_peak <= 0.72,
            "master FX output must stay within safety limiter ceiling: {max_peak}"
        );
    }

    #[test]
    fn stay_codes_keep_their_numbers_and_words() {
        let words = [
            "NONE",
            "STAY_HELD",
            "STAY_HELD_CHANGE_CANCELLED",
            "STAY_CHANGE_CANCELLED",
            "STAY_WITHDRAWN",
            "STAY_IN_TRANSITION",
            "STAY_TOO_LATE",
            "STAY_SPENT",
            "STAY_ALREADY_HELD",
            "STAY_NOT_HELD",
            "STAY_COMMITTED",
            "UNSUPPORTED",
        ];
        for (number, word) in words.iter().enumerate() {
            let code = StayCode::from_number(number as u32).unwrap();
            assert_eq!(code.number(), number as u32);
            assert_eq!(code.as_str(), *word);
            assert_eq!(code.accepted(), (1..=4).contains(&number), "{word}");
        }
        assert_eq!(StayCode::from_number(words.len() as u32), None);
    }

    #[test]
    fn scene_codes_keep_their_numbers_and_words() {
        // One table for a host: 0 to 11 are `StayCode`'s, and the scene answers go on from 12.
        let words = [
            (0, "NONE", false),
            (11, "UNSUPPORTED", false),
            (12, "SCENE_QUEUED", true),
            (13, "SCENE_CHANGE_CANCELLED", true),
            (14, "SCENE_ALREADY_PLAYING", true),
            (15, "SCENE_UNKNOWN", false),
            (16, "SCENE_NO_JOIN", false),
            (17, "SCENE_TOO_LATE", false),
            (18, "SCENE_IN_TRANSITION", false),
        ];
        for (number, word, accepted) in words {
            let code = SceneCode::from_number(number).unwrap();
            assert_eq!(code.number(), number);
            assert_eq!(code.as_str(), word);
            assert_eq!(code.accepted(), accepted, "{word}");
        }
        // A Stay answer's number is not a scene answer, and the two kinds share only NONE and UNSUPPORTED.
        for number in (1..=10).chain(19..=255) {
            assert_eq!(SceneCode::from_number(number), None, "{number}");
        }
        assert_eq!(StayCode::None.as_str(), SceneCode::None.as_str());
        assert_eq!(
            StayCode::Unsupported.number(),
            SceneCode::Unsupported.number()
        );
        assert_eq!(
            StayCode::Unsupported.as_str(),
            SceneCode::Unsupported.as_str()
        );
    }

    #[test]
    fn a_snapshot_is_never_a_mix_of_two_blocks() {
        // The audio thread publishes values that belong together; a reader on another thread sees one set or
        // the next, never some of each.
        const LAST: u32 = 200_000;
        let controls = Arc::new(MinstrelControls::default());
        let writer = Arc::clone(&controls);
        let audio = std::thread::spawn(move || {
            for n in 1..=LAST {
                writer.publish(
                    Some(StayCode::Held),
                    Some(SceneCode::Queued),
                    Some(ThemeId(n)),
                    Some(ThemeId(n + 1)),
                    n % 2 == 1,
                );
            }
        });
        let mut read = 0u64;
        loop {
            let now = controls.snapshot();
            read += 1;
            let Some(ThemeId(n)) = now.current else {
                // Before the first publication.
                assert_eq!(now, MinstrelControls::default().snapshot());
                continue;
            };
            assert_eq!(now.pending, Some(ThemeId(n + 1)));
            assert_eq!(now.held, n % 2 == 1);
            assert_eq!((now.stay.serial, now.stay.code), (n, StayCode::Held));
            assert_eq!((now.scene.serial, now.scene.code), (n, SceneCode::Queued));
            if n == LAST {
                break;
            }
        }
        audio.join().unwrap();
        assert!(read > 0);

        // A block that changes nothing writes nothing, and an answer alone moves only its own serial.
        let before = controls.snapshot();
        controls.publish(None, None, before.current, before.pending, before.held);
        assert_eq!(controls.snapshot(), before);
        controls.publish(
            None,
            Some(SceneCode::Unknown),
            before.current,
            before.pending,
            before.held,
        );
        let after = controls.snapshot();
        assert_eq!(after.stay, before.stay);
        assert_eq!(after.scene.serial, before.scene.serial + 1);
        assert_eq!(after.scene.code, SceneCode::Unknown);
    }

    /// A bridge may start before the bar it leads out of (its pickup). A player that asks for one block at a
    /// time must still play the pickup from its first frame, whatever the block size.
    #[test]
    fn a_bridge_pickup_is_heard_from_its_first_frame_at_every_block_size() {
        // Scenes 1 and 2 are silent, so the first sound is the bridge: a steady level from its first frame.
        // Scene 2 is asked for at frame 23,040 and the song leaves scene 1 at the bar, frame 96,000. Returns the
        // first frame that is heard.
        let first_heard = |block: u32, pickup: bool| -> usize {
            let rate = 48_000u32;
            let map = Arc::new(
                TempoMap::new(
                    rate,
                    &[TempoChange::new(0, 120_000)],
                    &[MeterChange::new(0, 4, 4)],
                )
                .unwrap(),
            );
            let level = |value: f32, frames: usize| -> Arc<AudioClip> {
                let channel = vec![value; frames];
                Arc::new(AudioClip::from_planar(rate, vec![channel.clone(), channel]).unwrap())
            };
            let mut bank = SegmentBank::default();
            bank.insert_theme(ThemeId(1), level(0.0, 384_000));
            bank.insert_theme(ThemeId(2), level(0.0, 384_000));
            bank.insert_bridge(BridgeId(10), level(0.25, 96_000));
            let scene = |id: u32| ThemeSpec {
                id: ThemeId(id),
                tempo_map: map.clone(),
                length_ticks: 16 * PPQ,
                exit_cues: vec![],
                post_exit_tail_frames: 0,
                default_sync: SyncRule::Grid(Grid::Bar),
                autonomous: None,
            };
            let graph = TransitionGraph::new(
                ThemeId(1),
                vec![scene(1), scene(2)],
                vec![BridgeSpec {
                    id: BridgeId(10),
                    tempo_map: map.clone(),
                    length_ticks: 4 * PPQ,
                    pre_entry_ticks: if pickup { PPQ } else { 0 },
                    post_exit_tail_frames: 0,
                }],
                vec![TransitionEdge {
                    from: ThemeId(1),
                    to: ThemeId(2),
                    sync: None,
                    kind: TransitionKind::Bridge(BridgeId(10)),
                }],
                vec![],
            )
            .unwrap();
            let controls = Arc::new(MinstrelControls::default());
            let proc = MinstrelProcess::new_interactive(graph, bank, 1, Arc::clone(&controls));
            let mut offline = Offline::new(rate, 2, block, Box::new(proc));
            let frames = block as usize;
            let mut buffer = vec![0.0f32; 2 * frames];
            let mut heard = Vec::new();
            for number in 0..(200_192 / frames) {
                if number * frames == 23_040 {
                    controls.request_theme(ThemeId(2));
                }
                offline.render(&mut buffer);
                heard.extend_from_slice(&buffer);
            }
            heard
                .chunks(2)
                .position(|frame| frame[0].abs() > 0.01)
                .expect("the bridge is heard")
        };

        // With no pickup the bridge starts at the bar. `at_the_bar` is frame 96,000 plus whatever the output
        // chain delays every sound by, which no block size changes.
        let at_the_bar = first_heard(512, false);
        for block in [64, 128, 512] {
            assert_eq!(
                first_heard(block, false),
                at_the_bar,
                "no pickup, blocks of {block}"
            );
            // One beat of pickup: the bridge is heard 24,000 frames before the bar.
            assert_eq!(
                first_heard(block, true) + 24_000,
                at_the_bar,
                "a one-beat pickup, blocks of {block}"
            );
        }
    }

    #[test]
    fn interactive_stay_takes_a_change_back_and_holds_the_scene() {
        // 600 blocks of 512 frames are 307,200 frames: three passes of a one-bar scene and a little more.
        const BLOCKS: usize = 600;
        let rate = 48_000u32;
        let map = Arc::new(
            TempoMap::new(
                rate,
                &[TempoChange::new(0, 120_000)],
                &[MeterChange::new(0, 4, 4)],
            )
            .unwrap(),
        );
        let tone = |freq: f32, len: usize| -> Arc<AudioClip> {
            let buf: Vec<f32> = (0..len)
                .map(|i| 0.3 * (i as f32 * freq / rate as f32 * std::f32::consts::TAU).sin())
                .collect();
            let encoded = qoa::encode_qoa(&[&buf, &buf], rate).unwrap();
            Arc::new(AudioClip::decode_bytes(&encoded).unwrap())
        };
        // Scenes 1 and 2 are one bar (96,000 frames). The bridge from 1 to 2 is two beats (48,000 frames).
        let mut bank = SegmentBank::default();
        bank.insert_theme(ThemeId(1), tone(220.0, 96_000));
        bank.insert_theme(ThemeId(2), tone(330.0, 96_000));
        bank.insert_bridge(BridgeId(10), tone(440.0, 48_000));
        let scene = |id: u32| ThemeSpec {
            id: ThemeId(id),
            tempo_map: map.clone(),
            length_ticks: 4 * PPQ,
            exit_cues: vec![],
            post_exit_tail_frames: 4_800,
            default_sync: SyncRule::Grid(Grid::Bar),
            autonomous: None,
        };
        let graph = TransitionGraph::new(
            ThemeId(1),
            vec![scene(1), scene(2)],
            vec![BridgeSpec {
                id: BridgeId(10),
                tempo_map: map.clone(),
                length_ticks: 2 * PPQ,
                pre_entry_ticks: 0,
                post_exit_tail_frames: 2_400,
            }],
            vec![TransitionEdge {
                from: ThemeId(1),
                to: ThemeId(2),
                sync: None,
                kind: TransitionKind::Bridge(BridgeId(10)),
            }],
            vec![],
        )
        .unwrap();

        // Plays the song from its start. `before` runs ahead of every block with the block's number, so what
        // it asks for is acted on in that block and answered by the time the next one starts.
        // `authored` makes the player take only the joins the song has.
        let play = |authored: bool,
                    before: &dyn Fn(usize, &MinstrelControls)|
         -> (Vec<f32>, Arc<MinstrelControls>) {
            let controls = Arc::new(MinstrelControls::default());
            let proc = MinstrelProcess::new_interactive(
                graph.clone(),
                bank.clone(),
                1,
                Arc::clone(&controls),
            )
            .with_authored_joins_only(authored);
            let mut offline = Offline::new(rate, 2, 512, Box::new(proc));
            let mut block = vec![0.0f32; 2 * 512];
            let mut heard = Vec::with_capacity(BLOCKS * block.len());
            for number in 0..BLOCKS {
                before(number, &controls);
                offline.render(&mut block);
                heard.extend_from_slice(&block);
            }
            (heard, controls)
        };
        let answer = |controls: &MinstrelControls| -> (u32, &'static str) {
            let report = controls.stay_report();
            (report.serial, report.code.as_str())
        };
        let scene_answer = |controls: &MinstrelControls| -> (u32, &'static str) {
            let report = controls.scene_report();
            (report.serial, report.code.as_str())
        };

        // Nothing asked: scene 1 plays round and round.
        let (alone, quiet) = play(false, &|_number: usize, _controls: &MinstrelControls| {});
        assert_eq!(answer(&quiet), (0, "NONE"));
        assert_eq!(scene_answer(&quiet), (0, "NONE"));
        assert_eq!(quiet.current_theme(), Some(ThemeId(1)));
        assert!(alone.iter().any(|sample| sample.abs() > 0.1));

        // Scene 2 asked for and nothing else: the bridge at the bar, then scene 2.
        let (moved, there) = play(false, &|number: usize, controls: &MinstrelControls| {
            if number == 10 {
                controls.request_theme(ThemeId(2));
            }
        });
        assert_eq!(there.current_theme(), Some(ThemeId(2)));
        assert!(moved != alone);

        // Scene 2 asked for and then Stay, in one block: the change is taken back and the pass end held.
        let (stayed, after) = play(
            false,
            &|number: usize, controls: &MinstrelControls| match number {
                10 => {
                    assert_eq!(answer(controls), (0, "NONE"));
                    assert_eq!(controls.current_theme(), Some(ThemeId(1)));
                    controls.request_theme(ThemeId(2));
                    controls.request_stay();
                }
                11 => {
                    assert_eq!(answer(controls), (1, "STAY_HELD_CHANGE_CANCELLED"));
                    assert!(controls.stay_report().code.accepted());
                    // Asked in one block, each has its own answer: the scene was queued, then the Stay took it back.
                    assert_eq!(scene_answer(controls), (1, "SCENE_QUEUED"));
                    assert_eq!(
                        controls.snapshot(),
                        ControlSnapshot {
                            stay: StayReport {
                                serial: 1,
                                code: StayCode::HeldChangeCancelled,
                            },
                            scene: SceneReport {
                                serial: 1,
                                code: SceneCode::Queued,
                            },
                            held: true,
                            current: Some(ThemeId(1)),
                            pending: None,
                        }
                    );
                    assert!(controls.stay_held());
                    assert_eq!(controls.pending_change(), None);
                    controls.request_stay();
                }
                12 => {
                    assert_eq!(answer(controls), (2, "STAY_ALREADY_HELD"));
                    assert!(!controls.stay_report().code.accepted());
                    assert!(controls.stay_held());
                }
                // Block 200 starts at frame 102,400: the held pass end (96,000) is behind, and this visit's one
                // Stay is used.
                200 => {
                    assert!(!controls.stay_held());
                    controls.request_stay();
                }
                201 => {
                    assert_eq!(answer(controls), (3, "STAY_SPENT"));
                    controls.withdraw_stay();
                }
                202 => assert_eq!(answer(controls), (4, "STAY_NOT_HELD")),
                _ => {}
            },
        );
        assert_eq!(answer(&after), (4, "STAY_NOT_HELD"));
        assert_eq!(after.current_theme(), Some(ThemeId(1)));
        assert_eq!(after.pending_change(), None);
        assert!(
            stayed == alone,
            "a change that Stay took back must leave no trace in the audio"
        );

        // Stay with nothing pending, then withdrawn: held, given back, and the audio is the same again.
        let (withdrawn, after) =
            play(
                false,
                &|number: usize, controls: &MinstrelControls| match number {
                    10 => controls.request_stay(),
                    11 => {
                        assert_eq!(answer(controls), (1, "STAY_HELD"));
                        assert!(controls.stay_held());
                        controls.withdraw_stay();
                    }
                    12 => {
                        assert_eq!(answer(controls), (2, "STAY_WITHDRAWN"));
                        assert!(!controls.stay_held());
                        controls.request_stay();
                    }
                    // The Stay was given back, so it can be used again in the same visit.
                    13 => assert_eq!(answer(controls), (3, "STAY_HELD")),
                    _ => {}
                },
            );
        assert_eq!(after.current_theme(), Some(ThemeId(1)));
        assert!(withdrawn == alone);

        // Stay inside the bridge (frames 96,000 to 144,000) is refused and the transition completes. Scene 2
        // is a new visit with its own Stay.
        let (bridged, after) =
            play(
                false,
                &|number: usize, controls: &MinstrelControls| match number {
                    10 => controls.request_theme(ThemeId(2)),
                    11 => assert_eq!(controls.pending_change(), Some(ThemeId(2))),
                    190 => controls.request_stay(),
                    191 => assert_eq!(answer(controls), (1, "STAY_IN_TRANSITION")),
                    300 => {
                        assert_eq!(controls.current_theme(), Some(ThemeId(2)));
                        controls.request_stay();
                    }
                    301 => {
                        assert_eq!(answer(controls), (2, "STAY_HELD"));
                        assert!(controls.stay_held());
                    }
                    _ => {}
                },
            );
        assert_eq!(after.current_theme(), Some(ThemeId(2)));
        assert!(bridged == moved);

        // Every scene request is answered, under its own serial. The answers change what is said, never what
        // is played: this run sounds like the one that only asked for scene 2.
        let (asked, after) = play(
            false,
            &|number: usize, controls: &MinstrelControls| match number {
                10 => controls.request_theme(ThemeId(2)),
                11 => {
                    assert_eq!(scene_answer(controls), (1, "SCENE_QUEUED"));
                    let now = controls.snapshot();
                    assert!(now.scene.code.accepted());
                    assert_eq!(now.current, Some(ThemeId(1)));
                    assert_eq!(now.pending, Some(ThemeId(2)));
                    assert!(!now.held);
                    assert_eq!(answer(controls), (0, "NONE"));
                    // The scene that is already pending: the same answer again.
                    controls.request_theme(ThemeId(2));
                }
                12 => {
                    assert_eq!(scene_answer(controls), (2, "SCENE_QUEUED"));
                    // A scene the song does not have.
                    controls.request_theme(ThemeId(9));
                }
                13 => {
                    assert_eq!(scene_answer(controls), (3, "SCENE_UNKNOWN"));
                    assert!(!controls.scene_report().code.accepted());
                    assert_eq!(controls.pending_change(), Some(ThemeId(2)));
                }
                // Inside the bridge (frames 96,000 to 144,000): refused, and the transition completes.
                190 => controls.request_theme(ThemeId(1)),
                191 => assert_eq!(scene_answer(controls), (4, "SCENE_IN_TRANSITION")),
                // In scene 2, asking for scene 2.
                300 => controls.request_theme(ThemeId(2)),
                301 => assert_eq!(scene_answer(controls), (5, "SCENE_ALREADY_PLAYING")),
                _ => {}
            },
        );
        assert_eq!(scene_answer(&after), (5, "SCENE_ALREADY_PLAYING"));
        assert_eq!(after.current_theme(), Some(ThemeId(2)));
        assert!(asked == moved);

        // Asking for the scene that plays takes a pending change back and holds nothing: the same audio as
        // nothing asked.
        let (kept, after) = play(
            false,
            &|number: usize, controls: &MinstrelControls| match number {
                10 => controls.request_theme(ThemeId(2)),
                11 => controls.request_theme(ThemeId(1)),
                12 => {
                    assert_eq!(scene_answer(controls), (2, "SCENE_CHANGE_CANCELLED"));
                    assert_eq!(controls.pending_change(), None);
                    assert!(!controls.stay_held());
                }
                _ => {}
            },
        );
        assert_eq!(after.current_theme(), Some(ThemeId(1)));
        assert!(kept == alone);

        // The song has no join from scene 2 to scene 1. A player that takes authored joins only says so and
        // stays in scene 2.
        let (_, after) = play(
            true,
            &|number: usize, controls: &MinstrelControls| match number {
                10 => controls.request_theme(ThemeId(2)),
                300 => controls.request_theme(ThemeId(1)),
                301 => {
                    assert_eq!(scene_answer(controls), (2, "SCENE_NO_JOIN"));
                    assert_eq!(controls.pending_change(), None);
                }
                _ => {}
            },
        );
        assert_eq!(after.current_theme(), Some(ThemeId(2)));

        // Without that setting the pair is crossed with a short fade at scene 2's end (frame 240,000), as before.
        let (_, after) = play(
            false,
            &|number: usize, controls: &MinstrelControls| match number {
                10 => controls.request_theme(ThemeId(2)),
                300 => controls.request_theme(ThemeId(1)),
                301 => {
                    assert_eq!(scene_answer(controls), (2, "SCENE_QUEUED"));
                    assert_eq!(controls.pending_change(), Some(ThemeId(1)));
                }
                _ => {}
            },
        );
        assert_eq!(after.current_theme(), Some(ThemeId(1)));

        // Paused: what was asked is kept, nothing is answered and no serial moves. The first block after the
        // resume answers both.
        let (_, after) = play(
            false,
            &|number: usize, controls: &MinstrelControls| match number {
                10 => {
                    controls.set_paused(true);
                    controls.request_stay();
                    controls.request_theme(ThemeId(9));
                }
                11..=20 => {
                    assert_eq!(answer(controls), (0, "NONE"));
                    assert_eq!(scene_answer(controls), (0, "NONE"));
                    assert_eq!(controls.current_theme(), Some(ThemeId(1)));
                    if number == 20 {
                        controls.set_paused(false);
                    }
                }
                21 => {
                    assert_eq!(answer(controls), (1, "STAY_HELD"));
                    assert_eq!(scene_answer(controls), (1, "SCENE_UNKNOWN"));
                }
                _ => {}
            },
        );
        assert_eq!(answer(&after), (1, "STAY_HELD"));
        assert_eq!(scene_answer(&after), (1, "SCENE_UNKNOWN"));

        // A player that is not playing an interactive song has no scene to ask for or stay in.
        let controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_linear(tone(220.0, 4_096), true, Arc::clone(&controls));
        let mut offline = Offline::new(rate, 2, 512, Box::new(proc));
        controls.request_stay();
        controls.request_theme(ThemeId(1));
        offline.render(&mut vec![0.0f32; 2 * 512]);
        assert_eq!(answer(&controls), (1, "UNSUPPORTED"));
        assert_eq!(scene_answer(&controls), (1, "UNSUPPORTED"));
        assert_eq!(controls.current_theme(), None);
        assert!(!controls.stay_held());
    }

    #[test]
    fn interactive_voice_pool_never_reallocates_and_evicts_expired_first() {
        let clip = Arc::new(AudioClip::from_planar(48_000, vec![vec![0.0; 128]; 2]).unwrap());
        let mut voices = Vec::with_capacity(MAX_INTERACTIVE_VOICES);
        let mk = |seg: u32, stop: Option<u64>, tail: u64| ActiveVoice {
            segment: SegmentRef::Theme(ThemeId(seg)),
            clip: Arc::clone(&clip),
            start_frame: 0,
            source_offset: 0,
            stop_frame: stop,
            tail_frames: tail,
        };

        // Fill pool: voice 0 is already expired at frame 100.
        push_bounded_voice(&mut voices, mk(0, Some(50), 20), 100);
        for i in 1..MAX_INTERACTIVE_VOICES {
            push_bounded_voice(&mut voices, mk(i as u32, None, 0), 100);
        }
        assert_eq!(voices.len(), MAX_INTERACTIVE_VOICES);
        assert_eq!(voices.capacity(), MAX_INTERACTIVE_VOICES);

        // Next push prunes expired voice 0 instead of evicting an active voice.
        push_bounded_voice(&mut voices, mk(999, None, 0), 100);
        assert_eq!(voices.capacity(), MAX_INTERACTIVE_VOICES);
        assert_eq!(voices.len(), MAX_INTERACTIVE_VOICES);
        assert!(
            voices
                .iter()
                .all(|v| v.segment != SegmentRef::Theme(ThemeId(0)))
        );
        assert!(
            voices
                .iter()
                .any(|v| v.segment == SegmentRef::Theme(ThemeId(999)))
        );

        // Pushing 20 more active voices never grows capacity.
        for i in 1000..1020 {
            push_bounded_voice(&mut voices, mk(i, None, 0), 100);
            assert_eq!(voices.capacity(), MAX_INTERACTIVE_VOICES);
            assert!(voices.len() <= MAX_INTERACTIVE_VOICES);
        }
    }

    #[test]
    fn linear_clip_resamples_accurately_across_unique_host_sample_rates() {
        // Generate a 440 Hz stereo sine wave recorded at 44,100 Hz
        let src_rate = 44_100u32;
        let frames = 44_100usize; // 1.0 second
        let sine: Vec<f32> = (0..frames)
            .map(|n| (std::f32::consts::TAU * 440.0 * (n as f32) / (src_rate as f32)).sin() * 0.5)
            .collect();
        let clip = Arc::new(AudioClip::from_planar(src_rate, vec![sine.clone(), sine]).unwrap());

        for host_rate in [22_050u32, 32_000, 48_000, 88_200, 96_000, 192_000, 352_800] {
            let controls = Arc::new(MinstrelControls::default());
            let proc = MinstrelProcess::new_linear(Arc::clone(&clip), false, controls);
            let render_frames = (host_rate as usize) / 2; // 0.5 s = 220 cycles of 440 Hz
            let mut offline = Offline::new(host_rate, 2, 128, Box::new(proc));
            let mut out = vec![0.0f32; render_frames * 2];
            offline.render(&mut out);

            // Count positive-going zero crossings on the left channel to verify true 440 Hz pitch
            let mut crossings = 0usize;
            for i in 1..render_frames {
                let prev = out[(i - 1) * 2];
                let curr = out[i * 2];
                assert!(curr.is_finite());
                if prev <= 0.0 && curr > 0.0 {
                    crossings += 1;
                }
            }
            assert!(
                (218..=222).contains(&crossings),
                "expected ~220 cycles of 440 Hz in 0.5 s at {host_rate} Hz, got {crossings}"
            );
        }
    }

    #[test]
    fn oversized_callback_blocks_mono_downmix_and_multichannel_zero_fill() {
        // L = +0.6, R = +0.2 -> mono downmix = +0.4
        let clip = Arc::new(
            AudioClip::from_planar(48_000, vec![vec![0.6; 2_048], vec![0.2; 2_048]]).unwrap(),
        );
        let controls = Arc::new(MinstrelControls::default());
        let mut proc = MinstrelProcess::new_linear(clip, true, controls);

        // Call render_interleaved directly WITHOUT prepare(), passing 1,024 frames (> 128-frame scratch) in mono (1 ch)
        let mut mono_out = vec![-1.0f32; 1_024];
        proc.render_interleaved(1_024, 1, &mut mono_out);
        assert!(
            mono_out.iter().all(|&x| (x - 0.4).abs() < 1e-4),
            "expected mono 0.5*(L+R)=0.4 across oversized 1024-frame block, got first={} last={}",
            mono_out[0],
            mono_out[1023]
        );

        // Call with 6-channel (5.1) output: ch 0 = 0.6, ch 1 = 0.2, ch 2..6 = 0.0
        let mut surr_out = vec![9.0f32; 300 * 6];
        proc.render_interleaved(300, 6, &mut surr_out);
        for f in 0..300 {
            let base = f * 6;
            assert!((surr_out[base] - 0.6).abs() < 1e-4);
            assert!((surr_out[base + 1] - 0.2).abs() < 1e-4);
            assert_eq!(&surr_out[base + 2..base + 6], &[0.0, 0.0, 0.0, 0.0]);
        }
    }
}
