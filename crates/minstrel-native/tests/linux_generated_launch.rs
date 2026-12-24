#![cfg(target_os = "linux")]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::{MinstrelControls, MinstrelProcess, PlayerError};
use minstrel_native::{RATE, SongOwner};
use serde_json::Value;

fn fixture(label: &str) -> PathBuf {
    std::env::var_os(label)
        .expect("elected generated input")
        .into()
}

fn control(label: &str) -> PathBuf {
    fixture("MINSTREL_LAUNCHER_CONTROLS").join(format!("{label}.sasplay"))
}

fn replay(path: &Path, destinations: [(&str, usize, i16); 3]) {
    let mut owner = SongOwner::default();
    owner.open(path).expect("qualified generated archive");
    let prior = owner.current.take().unwrap();
    let mut offline = Offline::new(RATE, 2, 128, Box::new(prior.bundle.process));
    let mut output = vec![0.0; (3 * 96_000 + 512) * 2];
    for (index, section) in output.chunks_mut(96_000 * 2).enumerate() {
        let mut blocks = section.chunks_mut(128 * 2);
        offline.render(blocks.next().unwrap());
        if let Some((theme, _, _)) = destinations.get(index) {
            prior.controls.request_theme(prior.bundle.theme_ids[*theme]);
        }
        for block in blocks {
            offline.render(block);
        }
    }

    let first_marker = output
        .as_chunks::<2>()
        .0
        .iter()
        .position(|pair| *pair == [3000.0 / 32_768.0; 2])
        .unwrap();
    let delay = first_marker.checked_sub(128).unwrap();
    for (index, (theme, offset, pcm)) in destinations.into_iter().enumerate() {
        for (delta, sample) in [(0, pcm), (32, pcm + 200)] {
            let frame = (index + 1) * 96_000 + offset + delta + delay;
            assert_eq!(
                output[frame * 2..frame * 2 + 2],
                [f32::from(sample) / 32_768.0; 2],
                "{theme} at {frame}"
            );
            assert_eq!(output[frame * 2 - 2..frame * 2], [0.0; 2]);
        }
    }
    eprintln!("measured native delay_frames={delay}");
}

#[test]
#[ignore = "needs generated songs; the MINSTREL_ variables below name them"]
fn original_experiment_reopens_and_changed_valid_roster_plays() {
    let exact = fixture("MINSTREL_LAUNCHER_EXPERIMENT");
    replay(
        &exact,
        [("B", 256, 3600), ("C", 384, 4200), ("A", 128, 3000)],
    );
    replay(
        &exact,
        [("C", 384, 4200), ("B", 256, 3600), ("A", 128, 3000)],
    );
    replay(
        &control("renamed"),
        [("B", 256, 3600), ("C", 384, 4200), ("A", 128, 3000)],
    );
}

#[test]
#[ignore = "needs generated songs; the MINSTREL_ variables below name them"]
fn invalid_replacements_keep_the_prepared_song() {
    let mut owner = SongOwner::default();
    owner
        .open(&fixture("MINSTREL_LAUNCHER_EXPERIMENT"))
        .unwrap();
    let playing = Arc::clone(&owner.current.as_ref().unwrap().controls);
    for (label, code) in [
        ("extra", "invalid_manifest"),
        ("missing", "invalid_manifest"),
        ("unknown", "unsupported_version"),
        ("path", "invalid_archive"),
        ("member_bound", "invalid_archive"),
        ("wrong_ppq", "invalid_manifest"),
        ("duplicate_ppq", "invalid_manifest"),
        ("duplicate_theme", "invalid_manifest"),
        ("not_wav", "stage_failed"),
        ("late_tick", "stage_failed"),
        ("tick_range", "stage_failed"),
        ("meter_range", "invalid_manifest"),
        ("entry_count", "invalid_archive"),
        ("duplicate_member", "invalid_archive"),
        ("compressed", "invalid_archive"),
    ] {
        let error = owner.open(&control(label)).unwrap_err();
        assert_eq!(error.code(), code, "{label}");
        assert!(Arc::ptr_eq(
            &playing,
            &owner.current.as_ref().unwrap().controls
        ));
        if label == "late_tick" {
            assert!(error.detail().contains("exceed i64"));
        }
        if label == "tick_range" {
            assert!(error.detail().contains("tempo-map range"));
        }
    }
}

#[test]
#[ignore = "needs generated songs; the MINSTREL_ variables below name them"]
fn late_invalid_theme_refuses_before_any_asset_callback() {
    let dir = fixture("MINSTREL_VERIFIED_FIXTURE");
    let manifest = std::fs::read_to_string(dir.join("manifest.json")).unwrap();
    let (prefix, suffix) = manifest.rsplit_once("3840").unwrap();
    let invalid = format!("{prefix}18446744073709551615{suffix}");
    let invoked = Cell::new(0);
    let result = MinstrelProcess::from_sasplay_manifest_with_ppq(
        &invalid,
        960,
        RATE,
        42,
        Arc::new(MinstrelControls::default()),
        |_| {
            invoked.set(invoked.get() + 1);
            Err(PlayerError::Decode(
                "asset callback must not be reached".into(),
            ))
        },
    );
    assert!(matches!(result, Err(PlayerError::Timebase(_))));
    assert_eq!(invoked.get(), 0);
}

#[test]
#[ignore = "needs generated songs; the MINSTREL_ variables below name them"]
fn actual_cli_reports_offline_and_refuses_legacy_and_live() {
    for (mode, path, status, code) in [
        (
            "--offline",
            Some(fixture("MINSTREL_LAUNCHER_EXPERIMENT")),
            "offline_rendered",
            0,
        ),
        (
            "--offline",
            Some(fixture("MINSTREL_LAUNCHER_LEGACY")),
            "unsupported_version",
            2,
        ),
        (
            "--play",
            Some(PathBuf::from("absent.sasplay")),
            "unsupported_live",
            2,
        ),
        ("--offline", Some(control("path")), "invalid_package", 2),
        (
            "--offline",
            Some(control("wrong_ppq")),
            "invalid_package",
            2,
        ),
        (
            "--offline",
            Some(PathBuf::from("absent.sasplay")),
            "invalid_package",
            2,
        ),
        ("--offline", None, "usage", 2),
        ("--play", None, "usage", 2),
        ("--capabilities", None, "unsupported", 0),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_minstrel"));
        command.arg(mode).args(path);
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(code), "mode {mode}");
        let line = if code == 0 {
            output.stdout
        } else {
            output.stderr
        };
        let result: Value = serde_json::from_slice(&line).unwrap();
        if mode == "--capabilities" {
            assert_eq!(result["live_output"], status);
        } else {
            assert_eq!(result["status"], status);
        }
    }
}
