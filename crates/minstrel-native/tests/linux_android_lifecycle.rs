#![cfg(any(target_os = "linux", target_os = "android"))]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

use minstrel_engine::android_play::{
    AndroidSafRejectReason, AndroidSafSnapshotRequest, MAX_SAF_SNAPSHOT_BYTES,
    validate_saf_snapshot_request,
};
use minstrel_native::android::{
    AndroidFocus, AndroidMinstrelSession, AndroidOpenError, AndroidPlaybackLifecycle as State,
    PreparedAndroidSong,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Input {
    path: PathBuf,
    bytes: u64,
    sha256: String,
}

impl Input {
    fn request(&self, label: &str) -> AndroidSafSnapshotRequest {
        AndroidSafSnapshotRequest {
            content_uri: format!("content://generated.lab/document/{label}.sasplay"),
            display_name: Some(format!("{label}.sasplay")),
            reported_bytes: self.bytes,
            sha256_hex: self.sha256.clone(),
            expected_sha256_hex: Some(self.sha256.clone()),
        }
    }

    fn prepare(
        &self,
        session: &AndroidMinstrelSession,
        label: &str,
    ) -> Result<PreparedAndroidSong, AndroidOpenError> {
        session.prepare(&self.request(label), File::open(&self.path).unwrap())
    }
}

fn inputs() -> BTreeMap<String, Input> {
    let index = std::env::var_os("MINSTREL_ANDROID_MATRIX_INPUTS").expect("verified fixture index");
    let mut inputs: BTreeMap<String, Input> =
        serde_json::from_slice(&fs::read(index).unwrap()).unwrap();
    let variable = Input {
        path: std::env::var_os("MINSTREL_VARIABLE_ARCHIVE")
            .expect("exact Three Tempos fixture")
            .into(),
        bytes: 1_159_465,
        sha256: "2ecaf5ac3f511e742a90bbcc6055851281edbf19aeee76ecf22b5a02b18a465e".into(),
    };
    inputs.insert("variable".into(), variable);
    inputs
}

#[test]
#[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
fn metadata_admission_and_playable_format_are_distinct() {
    let inputs = inputs();
    let mut session = AndroidMinstrelSession::default();
    let initial = inputs["explicit"].prepare(&session, "explicit").unwrap();
    assert!(session.generation().is_none());
    let owner = session.commit(initial).unwrap();
    assert!(session.focus_changed(owner, AndroidFocus::Granted));
    let start = session.request_stream_start(owner).unwrap();
    assert!(session.confirm_stream_started(start));
    let previous = Arc::clone(&session.active_song().unwrap().controls);

    for (label, expected) in [
        ("legacy", "unsupported_version"),
        ("future", "unsupported_version"),
        ("missing", "unsupported_version"),
        ("explicit_missing", "invalid_package"),
    ] {
        assert!(validate_saf_snapshot_request(&inputs[label].request(label)).is_ok());
        let actual = inputs[label].prepare(&session, label);
        assert!(matches!(actual, Err(AndroidOpenError::Package(ref error))
            if error.external_code() == expected));
        assert_eq!(session.generation(), Some(owner));
        assert_eq!(session.lifecycle(), Some(State::Playing));
        assert_eq!(
            session.active_snapshot().unwrap().sha256_hex,
            inputs["explicit"].sha256
        );
        assert!(Arc::ptr_eq(
            &previous,
            &session.active_song().unwrap().controls
        ));
    }

    let replacement = inputs["variable"].prepare(&session, "variable").unwrap();
    assert_eq!(session.generation(), Some(owner));
    let second = session.commit(replacement).unwrap();
    assert_ne!(owner, second);
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    assert_eq!(
        session.active_snapshot().unwrap().sha256_hex,
        inputs["variable"].sha256
    );
}

#[test]
#[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
fn provider_read_is_bounded_and_rehashes_the_bytes() {
    struct Counted {
        read: usize,
    }

    impl Read for Counted {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            buffer.fill(1);
            self.read += buffer.len();
            Ok(buffer.len())
        }
    }

    let inputs = inputs();
    let mut session = AndroidMinstrelSession::default();
    let initial = inputs["explicit"].prepare(&session, "explicit").unwrap();
    let owner = session.commit(initial).unwrap();
    let mut request = inputs["explicit"].request("explicit");
    let previous = Arc::clone(&session.active_song().unwrap().controls);
    let body = fs::read(&inputs["explicit"].path).unwrap();
    let mut changed = body.clone();
    changed[100] ^= 1;
    assert!(matches!(
        session.prepare(&request, changed.as_slice()),
        Err(AndroidOpenError::ByteDigest)
    ));
    assert!(matches!(
        session.prepare(&request, &body[..body.len() - 1]),
        Err(AndroidOpenError::ByteLength)
    ));
    request.expected_sha256_hex = Some("0".repeat(64));
    let mut reader = Counted { read: 0 };
    assert!(matches!(
        session.prepare(&request, &mut reader),
        Err(AndroidOpenError::Metadata(
            AndroidSafRejectReason::DigestMismatch { .. }
        ))
    ));
    assert_eq!(reader.read, 0);
    request.expected_sha256_hex = None;
    request.reported_bytes = MAX_SAF_SNAPSHOT_BYTES + 1;
    assert!(matches!(
        session.prepare(&request, &mut reader),
        Err(AndroidOpenError::Metadata(
            AndroidSafRejectReason::ExceedsMaxBytes { .. }
        ))
    ));
    assert_eq!(reader.read, 0);
    request.reported_bytes = 3;
    assert!(matches!(
        session.prepare(&request, &mut reader),
        Err(AndroidOpenError::ByteLength)
    ));
    assert_eq!(reader.read, 4);
    assert_eq!(session.generation(), Some(owner));
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    assert!(Arc::ptr_eq(
        &previous,
        &session.active_song().unwrap().controls
    ));
}

#[test]
#[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
fn playback_requires_focus_and_current_stream_confirmation() {
    let inputs = inputs();
    let mut session = AndroidMinstrelSession::default();
    let prepared = inputs["explicit"].prepare(&session, "explicit").unwrap();
    let generation = session.commit(prepared).unwrap();
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    assert!(session.request_stream_start(generation).is_none());
    assert!(session.focus_changed(generation, AndroidFocus::Granted));
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    let abandoned = session.request_stream_start(generation).unwrap();
    let current = session.request_stream_start(generation).unwrap();
    assert!(!session.confirm_stream_started(abandoned));
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    assert!(session.confirm_stream_started(current));
    assert_eq!(session.lifecycle(), Some(State::Playing));
    assert!(!session.confirm_stream_started(current));

    assert!(session.focus_changed(generation, AndroidFocus::Duck));
    assert_eq!(session.lifecycle(), Some(State::Ducked));
    assert!(session.focus_changed(generation, AndroidFocus::Granted));
    assert_eq!(session.lifecycle(), Some(State::Playing));

    assert!(session.route_disconnected(current));
    assert_eq!(session.lifecycle(), Some(State::ReopeningRoute));
    let reopen = session.request_stream_start(generation).unwrap();
    assert!(!session.route_disconnected(current));
    assert!(!session.confirm_stream_started(current));
    assert!(session.confirm_stream_started(reopen));
    assert_eq!(session.lifecycle(), Some(State::Playing));
    assert!(!session.route_disconnected(current));
    assert!(session.route_disconnected(reopen));
    let interrupted_reopen = session.request_stream_start(generation).unwrap();
    assert!(session.focus_changed(generation, AndroidFocus::LostTransiently));
    assert!(!session.confirm_stream_started(interrupted_reopen));
    assert_eq!(session.lifecycle(), Some(State::PausedTransient));
    assert!(session.focus_changed(generation, AndroidFocus::Granted));
    let resumed = session.request_stream_start(generation).unwrap();
    assert!(session.confirm_stream_started(resumed));
    assert!(!session.route_disconnected(current));
    assert_eq!(session.lifecycle(), Some(State::Playing));
    assert!(session.focus_changed(generation, AndroidFocus::LostPermanently));
    assert!(!session.focus_changed(generation, AndroidFocus::Granted));
    assert!(!session.route_disconnected(resumed));
    assert_eq!(session.lifecycle(), Some(State::StoppedFocusLoss));
}

#[test]
#[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
fn replaced_owner_and_superseded_candidates_cannot_change_new_owner() {
    let inputs = inputs();
    let mut session = AndroidMinstrelSession::default();
    let first = inputs["explicit"].prepare(&session, "explicit").unwrap();
    let old = session.commit(first).unwrap();
    assert!(session.focus_changed(old, AndroidFocus::Granted));
    let old_stream = session.request_stream_start(old).unwrap();
    assert!(session.confirm_stream_started(old_stream));
    let superseded = inputs["explicit"].prepare(&session, "explicit").unwrap();
    let replacement = inputs["variable"].prepare(&session, "variable").unwrap();
    let new = session.commit(replacement).unwrap();
    assert_ne!(old, new);
    assert!(!session.focus_changed(old, AndroidFocus::LostPermanently));
    assert!(session.request_stream_start(old).is_none());
    assert!(!session.confirm_stream_started(old_stream));
    assert!(!session.route_disconnected(old_stream));
    assert!(matches!(
        session.commit(superseded),
        Err(AndroidOpenError::SupersededCandidate)
    ));
    assert_eq!(session.generation(), Some(new));
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    assert_eq!(
        session.active_snapshot().unwrap().sha256_hex,
        inputs["variable"].sha256
    );
}

#[test]
#[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
fn selected_saf_bytes_replace_only_after_identity_verification() {
    let inputs = inputs();
    let mut session = AndroidMinstrelSession::default();
    let initial = inputs["explicit"].prepare(&session, "explicit").unwrap();
    let owner = session.commit(initial).unwrap();
    assert!(session.focus_changed(owner, AndroidFocus::Granted));
    let stream = session.request_stream_start(owner).unwrap();
    assert!(session.confirm_stream_started(stream));
    let previous = Arc::clone(&session.active_song().unwrap().controls);

    let fixture = &inputs["variable"];
    let request = fixture.request("variable");
    let bytes = fs::read(&fixture.path).unwrap();
    let mut changed = bytes.clone();
    changed[100] ^= 1;
    assert!(matches!(
        session.admit_selected_saf(owner.jni_token(), &request, &changed),
        Err(AndroidOpenError::ByteDigest)
    ));
    assert!(matches!(
        session.admit_selected_saf(owner.jni_token(), &request, &bytes[..bytes.len() - 1]),
        Err(AndroidOpenError::ByteLength)
    ));
    let mut mismatched_pin = request.clone();
    mismatched_pin.expected_sha256_hex = Some("0".repeat(64));
    assert!(matches!(
        session.admit_selected_saf(owner.jni_token(), &mismatched_pin, &bytes),
        Err(AndroidOpenError::Metadata(
            AndroidSafRejectReason::DigestMismatch { .. }
        ))
    ));
    assert_eq!(session.generation(), Some(owner));
    assert_eq!(session.lifecycle(), Some(State::Playing));
    assert_eq!(
        session.active_snapshot().unwrap().sha256_hex,
        inputs["explicit"].sha256
    );
    assert!(Arc::ptr_eq(
        &previous,
        &session.active_song().unwrap().controls
    ));

    let replacement = session
        .admit_selected_saf(owner.jni_token(), &request, &bytes)
        .unwrap();
    assert_ne!(replacement, owner);
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    let admitted = session.active_snapshot().unwrap();
    assert_eq!(admitted.byte_len, fixture.bytes);
    assert_eq!(admitted.sha256_hex, fixture.sha256);
    assert_eq!(admitted.content_uri, request.content_uri);
}

#[test]
#[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
fn delayed_picker_result_cannot_replace_the_current_owner() {
    let inputs = inputs();
    let mut session = AndroidMinstrelSession::default();
    let first = &inputs["explicit"];
    let first_request = first.request("explicit");
    let first_bytes = fs::read(&first.path).unwrap();
    let old = session
        .admit_selected_saf(0, &first_request, &first_bytes)
        .unwrap();
    let second = &inputs["variable"];
    let second_bytes = fs::read(&second.path).unwrap();
    let current = session
        .admit_selected_saf(old.jni_token(), &second.request("variable"), &second_bytes)
        .unwrap();

    for stale_owner in [0, old.jni_token()] {
        assert!(matches!(
            session.admit_selected_saf(stale_owner, &first_request, &first_bytes),
            Err(AndroidOpenError::SupersededCandidate)
        ));
    }
    assert_eq!(session.generation(), Some(current));
    assert_eq!(session.lifecycle(), Some(State::Prepared));
    assert_eq!(session.active_snapshot().unwrap().sha256_hex, second.sha256);
}

mod stream_owner {
    use super::*;
    use std::cell::RefCell;

    use aethergate::{
        DeviceInfo, Direction, EventSink, FakeDriver, FakeHost, Host, HostError, OpenError,
        OpenRequest, Process, Stream, Want, Watch,
    };
    use minstrel_native::{SongOwner, android::AndroidStreamError};

    // The existing manual fake keeps all device wakes deterministic.
    #[derive(Default)]
    struct ManualHost {
        host: FakeHost,
        drivers: RefCell<Vec<FakeDriver>>,
        stopped_on_open: bool,
    }

    impl Host for ManualHost {
        fn name(&self) -> &str {
            self.host.name()
        }

        fn devices(&self) -> Result<Vec<DeviceInfo>, HostError> {
            self.host.devices()
        }

        fn watch(&self, sink: EventSink) -> Result<Watch, HostError> {
            self.host.watch(sink)
        }

        fn open(
            &self,
            request: &OpenRequest,
            process: Box<dyn Process>,
        ) -> Result<Stream, OpenError> {
            let (stream, mut driver) = self.host.open_manual(request, process)?;
            if self.stopped_on_open {
                driver.lose();
            }
            self.drivers.borrow_mut().push(driver);
            Ok(stream)
        }
    }

    impl Input {
        fn fresh_process(&self) -> Box<dyn Process> {
            let mut owner = SongOwner::default();
            owner.open(&self.path).unwrap();
            Box::new(owner.current.unwrap().bundle.process)
        }
    }

    fn assert_estuary(driver: &mut FakeDriver) {
        let stereo = driver.tick(256, &[]);
        assert_eq!(stereo.len(), 512);
        for (frame, pcm16) in [(160, 2600_i16), (200, 2850)] {
            let expected = f32::from(pcm16) / 32768.0;
            assert_eq!(&stereo[frame * 2..frame * 2 + 2], &[expected; 2]);
        }
    }

    #[test]
    #[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
    fn stop_and_route_reopen_drain_only_the_current_stream() {
        let inputs = inputs();
        let fixture = &inputs["variable"];
        let mut session = AndroidMinstrelSession::default();
        let prepared = fixture.prepare(&session, "variable").unwrap();
        let owner = session.commit(prepared).unwrap();
        let host = ManualHost::default();
        let request = OpenRequest::new(Direction::Output);
        assert!(session.focus_changed(owner, AndroidFocus::Granted));

        let first = session.request_stream_start(owner).unwrap();
        session
            .open_stream(first, &host, &request, fixture.fresh_process())
            .unwrap();
        assert_eq!(session.lifecycle(), Some(State::Playing));
        assert_estuary(&mut host.drivers.borrow_mut()[0]);
        assert!(matches!(
            session.stop_stream(0),
            Err(AndroidStreamError::SupersededOwner)
        ));
        assert_eq!(host.drivers.borrow_mut()[0].tick(64, &[]).len(), 128);

        session.stop_stream(owner.jni_token()).unwrap();
        session.stop_stream(owner.jni_token()).unwrap();
        assert_eq!(session.lifecycle(), Some(State::Prepared));
        assert!(host.drivers.borrow_mut()[0].tick(64, &[]).is_empty());
        assert!(matches!(
            session.open_stream(first, &host, &request, fixture.fresh_process()),
            Err(AndroidStreamError::SupersededAttempt)
        ));
        assert_eq!(host.drivers.borrow().len(), 1);

        let second = session.request_stream_start(owner).unwrap();
        session
            .open_stream(second, &host, &request, fixture.fresh_process())
            .unwrap();
        assert_estuary(&mut host.drivers.borrow_mut()[1]);
        assert!(!session.route_disconnected(first));
        assert_eq!(host.drivers.borrow_mut()[1].tick(64, &[]).len(), 128);
        host.drivers.borrow_mut()[1].lose();
        assert!(session.poll_stopped_stream(owner));
        assert!(!session.route_disconnected(second));
        assert!(host.drivers.borrow_mut()[1].tick(64, &[]).is_empty());
        assert_eq!(session.lifecycle(), Some(State::ReopeningRoute));

        let third = session.request_stream_start(owner).unwrap();
        session
            .open_stream(third, &host, &request, fixture.fresh_process())
            .unwrap();
        assert_estuary(&mut host.drivers.borrow_mut()[2]);
        let replacement = inputs["explicit"].prepare(&session, "explicit").unwrap();
        let replacement = session.commit(replacement).unwrap();
        assert_ne!(owner, replacement);
        assert!(host.drivers.borrow_mut()[2].tick(64, &[]).is_empty());
        assert!(matches!(
            session.stop_stream(owner.jni_token()),
            Err(AndroidStreamError::SupersededOwner)
        ));
        assert_eq!(session.generation(), Some(replacement));
        assert_eq!(session.lifecycle(), Some(State::Prepared));

        assert!(session.focus_changed(replacement, AndroidFocus::Granted));
        let current = session.request_stream_start(replacement).unwrap();
        session
            .open_stream(current, &host, &request, inputs["explicit"].fresh_process())
            .unwrap();
        host.drivers.borrow_mut()[3].lose();
        assert!(!session.poll_stopped_stream(owner));
        assert_eq!(session.lifecycle(), Some(State::Playing));
        assert!(session.poll_stopped_stream(replacement));
        assert!(host.drivers.borrow_mut()[3].tick(64, &[]).is_empty());
    }

    #[test]
    #[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
    fn refused_open_clears_the_attempt_and_focus_loss_drains_the_stream() {
        let inputs = inputs();
        let fixture = &inputs["variable"];
        let mut session = AndroidMinstrelSession::default();
        let prepared = fixture.prepare(&session, "variable").unwrap();
        let owner = session.commit(prepared).unwrap();
        let host = ManualHost::default();
        assert!(session.focus_changed(owner, AndroidFocus::Granted));

        let mut request = OpenRequest::new(Direction::Output);
        request.rate = Want::Require(1);
        let rejected = session.request_stream_start(owner).unwrap();
        assert!(matches!(
            session.open_stream(rejected, &host, &request, fixture.fresh_process()),
            Err(AndroidStreamError::Audio(OpenError::Unsupported { .. }))
        ));
        assert!(host.drivers.borrow().is_empty());
        assert!(!session.confirm_stream_started(rejected));
        assert_eq!(session.lifecycle(), Some(State::Prepared));

        request.rate = Want::Require(48_000);
        let valid = session.request_stream_start(owner).unwrap();
        session
            .open_stream(valid, &host, &request, fixture.fresh_process())
            .unwrap();
        assert_estuary(&mut host.drivers.borrow_mut()[0]);
        assert!(session.focus_changed(owner, AndroidFocus::LostPermanently));
        assert!(host.drivers.borrow_mut()[0].tick(64, &[]).is_empty());
        session.stop_stream(owner.jni_token()).unwrap();
        assert!(!session.focus_changed(owner, AndroidFocus::Granted));
        assert_eq!(session.lifecycle(), Some(State::StoppedFocusLoss));
    }

    #[test]
    #[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
    fn stop_refuses_an_externally_owned_stream() {
        let inputs = inputs();
        let mut session = AndroidMinstrelSession::default();
        let prepared = inputs["explicit"].prepare(&session, "explicit").unwrap();
        let owner = session.commit(prepared).unwrap();
        assert!(session.focus_changed(owner, AndroidFocus::Granted));
        let external = session.request_stream_start(owner).unwrap();
        assert!(session.confirm_stream_started(external));

        assert!(matches!(
            session.stop_stream(owner.jni_token()),
            Err(AndroidStreamError::Audio(OpenError::Unsupported { .. }))
        ));
        assert_eq!(session.lifecycle(), Some(State::Playing));
        assert!(session.route_disconnected(external));
    }

    #[test]
    #[ignore = "needs generated songs: MINSTREL_ANDROID_MATRIX_INPUTS and MINSTREL_VARIABLE_ARCHIVE"]
    fn a_stream_lost_before_publication_cannot_elect_playing() {
        let inputs = inputs();
        let fixture = &inputs["variable"];
        let mut session = AndroidMinstrelSession::default();
        let prepared = fixture.prepare(&session, "variable").unwrap();
        let owner = session.commit(prepared).unwrap();
        assert!(session.focus_changed(owner, AndroidFocus::Granted));
        let host = ManualHost {
            stopped_on_open: true,
            ..Default::default()
        };
        let attempt = session.request_stream_start(owner).unwrap();
        assert!(matches!(
            session.open_stream(
                attempt,
                &host,
                &OpenRequest::new(Direction::Output),
                fixture.fresh_process()
            ),
            Err(AndroidStreamError::Audio(OpenError::Backend { .. }))
        ));
        assert!(!session.confirm_stream_started(attempt));
        assert_eq!(session.lifecycle(), Some(State::Prepared));
        assert_eq!(session.generation(), Some(owner));
        assert!(host.drivers.borrow_mut()[0].tick(64, &[]).is_empty());
    }
}
