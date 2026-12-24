//! `minstrel --offline` plays a version 3 song whole: its scenes, their joins, the exit and the final silence.

use std::process::{Command, Output};

use serde_json::{Value, json};

fn offline(path: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_minstrel"));
    command.args(["--offline", path]).output().unwrap()
}

/// The hash is of the same pass put together from the song's manifest and another FLAC decoder.
#[test]
fn a_song_is_rendered_whole() {
    let song = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../minstrel-engine/tests/two-scenes.sasplay"
    );
    let output = offline(song);
    assert!(output.status.success());
    let heard: Value = serde_json::from_slice(&output.stdout).unwrap();
    let expected = json!({
        "status": "offline_rendered",
        "rate_hz": 48_000,
        "channels": 2,
        "frames": 779_520,
        "peak": 0.25,
        "pcm_sha256": "2e8f159a5158f7b57ffa889e26006de24d1e2b458b4099a8b35cf5313feeb812",
    });
    assert_eq!(heard, expected);
}

#[test]
fn a_file_that_is_no_song_is_refused_by_code() {
    let output = offline(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    assert_eq!(output.status.code(), Some(2));
    let refused: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(refused["status"], "ARCHIVE_MALFORMED");
}
