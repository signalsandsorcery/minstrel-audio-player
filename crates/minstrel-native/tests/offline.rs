//! `minstrel --offline` plays a version 3 song whole: its scenes, their joins, the exit and the final silence.

use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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
fn what_is_heard_can_be_kept_as_a_wav_file() {
    let song = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../minstrel-engine/tests/two-scenes.sasplay"
    );
    let wav = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("heard.wav");
    let _ = std::fs::remove_file(&wav);
    let render = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_minstrel"));
        command.arg("--offline-wav").arg(song).arg(&wav);
        command.output().unwrap()
    };
    let output = render();
    assert!(output.status.success());
    assert_eq!(output.stdout, offline(song).stdout);
    let heard: Value = serde_json::from_slice(&output.stdout).unwrap();
    let bytes = std::fs::read(&wav).unwrap();
    assert_eq!(bytes.len(), 44 + 779_520 * 4);
    assert_eq!(&bytes[40..44], (779_520u32 * 4).to_le_bytes());
    let digest = Sha256::digest(&bytes[44..]);
    let digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(heard["pcm_sha256"], digest);

    // A file that is there is not written over.
    assert_eq!(render().status.code(), Some(2));
    assert!(std::fs::read(&wav).unwrap() == bytes);
}

fn offline_charm(mode: &str, path: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_minstrel"));
    command
        .args(["--offline-charm", mode, path])
        .output()
        .unwrap()
}

#[test]
fn a_file_that_is_no_song_is_refused_by_code() {
    let output = offline(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    assert_eq!(output.status.code(), Some(2));
    let refused: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(refused["status"], "ARCHIVE_MALFORMED");
}

#[test]
fn cli_charm_harness_verifies_beatrify_voice_hostile_stall_shedding_and_original_mix_hash() {
    let song = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../minstrel-engine/tests/two-scenes.sasplay"
    );

    // 1. Original Mix bypass matches untouched `--offline` SHA-256 bit-for-bit.
    let orig_out = offline_charm("original-mix", song);
    assert!(orig_out.status.success());
    let orig: Value = serde_json::from_slice(&orig_out.stdout).unwrap();
    assert_eq!(orig["charm_badge"], "ORIGINAL MIX");
    assert_eq!(
        orig["pcm_sha256"],
        "2e8f159a5158f7b57ffa889e26006de24d1e2b458b4099a8b35cf5313feeb812"
    );

    // 2. Beatrify stays CHARM ACTIVE across all 779,520 frames and adds rhythmic energy.
    let beat_out = offline_charm("beatrify", song);
    assert!(beat_out.status.success());
    let beat: Value = serde_json::from_slice(&beat_out.stdout).unwrap();
    assert_eq!(beat["charm_badge"], "CHARM ACTIVE");
    assert_eq!(beat["quality_tier"], "Full");
    assert_eq!(beat["frames"], 779_520);
    assert_ne!(beat["pcm_sha256"], orig["pcm_sha256"]);

    // 3. Voice Overlay stays CHARM ACTIVE across all 779,520 frames.
    let voice_out = offline_charm("voice-overlay", song);
    assert!(voice_out.status.success());
    let voice: Value = serde_json::from_slice(&voice_out.stdout).unwrap();
    assert_eq!(voice["charm_badge"], "CHARM ACTIVE");
    assert_eq!(voice["quality_tier"], "Full");
    assert_eq!(voice["frames"], 779_520);

    // 4. Hostile Stall (50 ms overrun + NaN injection) sheds onto CHARM SHED / BypassDsp with 0 dropped frames!
    let stall_out = offline_charm("hostile-stall", song);
    assert!(stall_out.status.success());
    let stall: Value = serde_json::from_slice(&stall_out.stdout).unwrap();
    assert_eq!(stall["charm_badge"], "CHARM SHED");
    assert_eq!(stall["quality_tier"], "BypassDsp");
    assert_eq!(stall["frames"], 779_520);
    assert!(stall["protected_blocks"].as_u64().unwrap() > 6_000);
}

#[test]
fn a_charm_that_the_artist_does_not_allow_leaves_the_song_as_it_is() {
    let song = include_bytes!("../../minstrel-engine/tests/two-scenes-v1.sasplay");
    let mut song = runepact_container::open_sasplay_archive(song, &[]).unwrap();
    song.members.remove("manifest.json");
    song.work.pact.allow_overlay_audio = false;
    let song = runepact_container::write_sasplay_archive(&song.work, &song.members).unwrap();
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-overlay.sasplay");
    std::fs::write(&path, song).unwrap();
    let told = |mode: &str| -> Value {
        let output = offline_charm(mode, path.to_str().unwrap());
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let [song, refused, allowed] = ["original-mix", "beatrify", "pocket-dub"].map(told);
    assert_eq!(refused["charm_allowed"], false);
    assert_eq!(refused["charm_mode"], "original-mix");
    assert_eq!(refused["pcm_sha256"], song["pcm_sha256"]);
    assert_eq!(allowed["charm_allowed"], true);
    assert_ne!(allowed["pcm_sha256"], song["pcm_sha256"]);
}
