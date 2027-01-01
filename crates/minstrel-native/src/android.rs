//! Native Android owner preparation and callback admission.
//! The Android wrapper provides focus, the audio host and the process on its control queue.

use std::io::Read;

use aethergate::{Host, OpenError as AudioOpenError, OpenRequest, Process, Stream};
use minstrel_engine::android_play::{
    AdmittedSafMetadata, AndroidSafRejectReason, AndroidSafSnapshotRequest,
    validate_saf_snapshot_request,
};
use sha2::{Digest, Sha256};

use crate::{OpenError, PreparedSong, prepare_song};
use minstrel_engine::song::Ending;

#[derive(Debug)]
pub enum AndroidOpenError {
    Metadata(AndroidSafRejectReason),
    Read(std::io::Error),
    ByteLength,
    ByteDigest,
    Package(OpenError),
    SupersededCandidate,
    GenerationExhausted,
}

impl std::fmt::Display for AndroidOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Metadata(reason) => write!(f, "{reason}"),
            Self::Read(error) => write!(f, "the song could not be read: {error}"),
            Self::ByteLength => {
                f.write_str("the song does not have the reported length. Ask for the file again")
            }
            Self::ByteDigest => {
                f.write_str("the song does not have the reported digest. Ask for the file again")
            }
            Self::Package(error) => write!(f, "{error}"),
            Self::SupersededCandidate => {
                f.write_str("the player's song changed in the meantime. Prepare this one again")
            }
            Self::GenerationExhausted => {
                f.write_str("this owner has no more generations. Create a new owner")
            }
        }
    }
}

impl std::error::Error for AndroidOpenError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerGeneration(u64);

impl OwnerGeneration {
    /// Opaque owner token for a Java long. Zero represents the absence of an owner.
    pub fn jni_token(self) -> i64 {
        self.0.cast_signed()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamAttempt {
    owner: OwnerGeneration,
    sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidPlaybackLifecycle {
    Prepared,
    Playing,
    Ducked,
    PausedTransient,
    StoppedFocusLoss,
    ReopeningRoute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidFocus {
    Granted,
    Duck,
    LostTransiently,
    LostPermanently,
}

#[derive(Debug)]
pub enum AndroidStreamError {
    SupersededAttempt,
    SupersededOwner,
    Audio(AudioOpenError),
}

impl std::fmt::Display for AndroidStreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SupersededAttempt => {
                f.write_str("this attempt to open the stream is no longer the current one. Drop it")
            }
            Self::SupersededOwner => {
                f.write_str("this song does not own the player any more. Leave the stream alone")
            }
            Self::Audio(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for AndroidStreamError {}

pub struct PreparedAndroidSong {
    previous_owner: Option<OwnerGeneration>,
    metadata: AdmittedSafMetadata,
    song: PreparedSong,
}

impl PreparedAndroidSong {
    /// Supplies the verified, fresh process for a stream that the wrapper is opening.
    pub fn into_process(self) -> Box<dyn Process> {
        Box::new(self.song.bundle.process)
    }
}

struct ActiveSong {
    // Drop the stream and drain its callbacks before releasing song state.
    stream: Option<Stream>,
    generation: OwnerGeneration,
    metadata: AdmittedSafMetadata,
    song: PreparedSong,
    lifecycle: AndroidPlaybackLifecycle,
    focused: bool,
    sequence: u64,
    pending: Option<StreamAttempt>,
    running: Option<StreamAttempt>,
}

impl ActiveSong {
    fn finish_start(&mut self, attempt: StreamAttempt) {
        self.pending = None;
        self.running = Some(attempt);
        self.lifecycle = AndroidPlaybackLifecycle::Playing;
    }

    fn close_stream(&mut self) {
        self.pending = None;
        self.running = None;
        drop(self.stream.take());
    }
}

#[derive(Default)]
pub struct AndroidMinstrelSession {
    active: Option<ActiveSong>,
}

impl AndroidMinstrelSession {
    /// Admits the exact bytes delivered by the picker and elects them for this session.
    ///
    /// The wrapper captures the session's owner token when it starts the selection and
    /// calls this on the same serial owner queue that applies all other owner changes.
    pub fn admit_selected_saf(
        &mut self,
        expected_owner: i64,
        request: &AndroidSafSnapshotRequest,
        bytes: &[u8],
    ) -> Result<OwnerGeneration, AndroidOpenError> {
        if expected_owner != self.generation().map_or(0, OwnerGeneration::jni_token) {
            return Err(AndroidOpenError::SupersededCandidate);
        }
        let candidate = self.prepare(request, bytes)?;
        self.commit(candidate)
    }

    /// Bounded provider read and native package preparation. The existing owner is untouched.
    pub fn prepare(
        &self,
        request: &AndroidSafSnapshotRequest,
        provider: impl Read,
    ) -> Result<PreparedAndroidSong, AndroidOpenError> {
        let metadata =
            validate_saf_snapshot_request(request).map_err(AndroidOpenError::Metadata)?;
        let mut body = Vec::new();
        provider
            .take(metadata.byte_len + 1)
            .read_to_end(&mut body)
            .map_err(AndroidOpenError::Read)?;
        if body.len() as u64 != metadata.byte_len {
            return Err(AndroidOpenError::ByteLength);
        }
        if format!("{:x}", Sha256::digest(&body)) != metadata.sha256_hex {
            return Err(AndroidOpenError::ByteDigest);
        }
        let song = prepare_song(body, Ending::StartOver).map_err(AndroidOpenError::Package)?;
        Ok(PreparedAndroidSong {
            previous_owner: self.generation(),
            metadata,
            song,
        })
    }

    /// Elects only a prepared candidate for the owner against which it was prepared.
    pub fn commit(
        &mut self,
        candidate: PreparedAndroidSong,
    ) -> Result<OwnerGeneration, AndroidOpenError> {
        if candidate.previous_owner != self.generation() {
            return Err(AndroidOpenError::SupersededCandidate);
        }
        let next = self.generation().map_or(0, |owner| owner.0);
        let generation = OwnerGeneration(
            next.checked_add(1)
                .ok_or(AndroidOpenError::GenerationExhausted)?,
        );
        self.active = Some(ActiveSong {
            stream: None,
            generation,
            metadata: candidate.metadata,
            song: candidate.song,
            lifecycle: AndroidPlaybackLifecycle::Prepared,
            focused: false,
            sequence: 0,
            pending: None,
            running: None,
        });
        Ok(generation)
    }

    pub fn generation(&self) -> Option<OwnerGeneration> {
        self.active.as_ref().map(|active| active.generation)
    }

    pub fn lifecycle(&self) -> Option<AndroidPlaybackLifecycle> {
        self.active.as_ref().map(|active| active.lifecycle)
    }

    pub fn active_song(&self) -> Option<&PreparedSong> {
        self.active.as_ref().map(|active| &active.song)
    }

    pub fn active_snapshot(&self) -> Option<&AdmittedSafMetadata> {
        self.active.as_ref().map(|active| &active.metadata)
    }

    pub fn focus_changed(&mut self, owner: OwnerGeneration, focus: AndroidFocus) -> bool {
        use AndroidPlaybackLifecycle as State;

        let Some(active) = self.active.as_mut().filter(|active| {
            active.generation == owner && active.lifecycle != State::StoppedFocusLoss
        }) else {
            return false;
        };
        active.focused = focus == AndroidFocus::Granted;
        match focus {
            AndroidFocus::Granted => {
                if active.lifecycle == State::Ducked {
                    active.lifecycle = State::Playing;
                }
            }
            AndroidFocus::Duck => {
                active.pending = None;
                if active.lifecycle == State::Playing {
                    active.lifecycle = State::Ducked;
                }
            }
            AndroidFocus::LostTransiently | AndroidFocus::LostPermanently => {
                active.close_stream();
                active.lifecycle = if focus == AndroidFocus::LostPermanently {
                    State::StoppedFocusLoss
                } else {
                    State::PausedTransient
                };
            }
        }
        true
    }

    /// Issues a new stream attempt after focus is granted. A retry invalidates the old attempt.
    pub fn request_stream_start(&mut self, owner: OwnerGeneration) -> Option<StreamAttempt> {
        let active = self.active.as_mut().filter(|active| {
            active.generation == owner && active.focused && active.running.is_none()
        })?;
        active.sequence = active.sequence.checked_add(1)?;
        let attempt = StreamAttempt {
            owner,
            sequence: active.sequence,
        };
        active.pending = Some(attempt);
        Some(attempt)
    }

    fn pending_stream(&mut self, attempt: StreamAttempt) -> Option<&mut ActiveSong> {
        self.active.as_mut().filter(|active| {
            active.generation == attempt.owner && active.focused && active.pending == Some(attempt)
        })
    }

    /// Opens and owns a stream for an issued attempt on the serial control queue.
    /// The caller supplies a fresh process for the attempt's admitted song.
    pub fn open_stream(
        &mut self,
        attempt: StreamAttempt,
        host: &dyn Host,
        request: &OpenRequest,
        process: Box<dyn Process>,
    ) -> Result<(), AndroidStreamError> {
        let active = self
            .pending_stream(attempt)
            .ok_or(AndroidStreamError::SupersededAttempt)?;
        let stream = match host.open(request, process) {
            Ok(stream) => stream,
            Err(error) => {
                active.pending = None;
                return Err(AndroidStreamError::Audio(error));
            }
        };
        if stream.is_stopped() {
            active.pending = None;
            return Err(AndroidStreamError::Audio(AudioOpenError::Backend {
                code: -1,
                text: "Android output stopped before stream publication".into(),
            }));
        }
        active.stream = Some(stream);
        active.finish_start(attempt);
        Ok(())
    }

    /// Called only after the platform confirms that an externally owned stream started.
    pub fn confirm_stream_started(&mut self, attempt: StreamAttempt) -> bool {
        let Some(active) = self.pending_stream(attempt) else {
            return false;
        };
        active.finish_start(attempt);
        true
    }

    /// Stops the selected owner's stream and retains the admitted snapshot for reopening.
    pub fn stop_stream(&mut self, expected_owner: i64) -> Result<(), AndroidStreamError> {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.generation.jni_token() == expected_owner)
        else {
            return Err(AndroidStreamError::SupersededOwner);
        };
        if active.running.is_some() && active.stream.is_none() {
            return Err(AndroidStreamError::Audio(AudioOpenError::Unsupported {
                what: "stop of externally owned Android stream".into(),
            }));
        }
        active.close_stream();
        if active.lifecycle != AndroidPlaybackLifecycle::StoppedFocusLoss {
            active.lifecycle = AndroidPlaybackLifecycle::Prepared;
        }
        Ok(())
    }

    /// Observes a stopped platform stream from the current owner's serial queue.
    pub fn poll_stopped_stream(&mut self, owner: OwnerGeneration) -> bool {
        let Some(attempt) = self
            .active
            .as_ref()
            .filter(|active| {
                active.generation == owner && active.stream.as_ref().is_some_and(Stream::is_stopped)
            })
            .and_then(|active| active.running)
        else {
            return false;
        };
        self.route_disconnected(attempt)
    }

    pub fn route_disconnected(&mut self, attempt: StreamAttempt) -> bool {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.generation == attempt.owner && active.running == Some(attempt))
        else {
            return false;
        };
        active.close_stream();
        active.lifecycle = AndroidPlaybackLifecycle::ReopeningRoute;
        true
    }
}
