//! The shared kit through the audio process itself, sample for sample.
//! `SASPLAY_KIT=<kit folder> cargo test -p minstrel-engine --test song_kit -- --ignored`.

mod listener;

use std::ops::Range;
use std::path::PathBuf;

use listener::Listener;
use minstrel_engine::song::{Ending, PHONE, PlayableSong, open_song, open_song_with};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn plays() -> Vec<(Value, PlayableSong)> {
    let kit =
        PathBuf::from(std::env::var_os("SASPLAY_KIT").expect("SASPLAY_KIT names the kit's folder"));
    let expected: Value =
        serde_json::from_slice(&std::fs::read(kit.join("expected.json")).unwrap()).unwrap();
    let songs = expected["songs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|song| song["expect"] == "play");
    let songs = songs.map(|song| {
        let bytes = std::fs::read(kit.join(song["file"].as_str().unwrap())).unwrap();
        (song.clone(), open_song(&bytes).unwrap())
    });
    songs.collect()
}

fn pcm(listener: &Listener, frames: Range<usize>) -> String {
    let mut digest = Sha256::new();
    for sample in &listener.heard[frames.start * 2..frames.end * 2] {
        let value = sample * 32_768.0;
        assert_eq!(value, value.round(), "a sample is not one of the song's");
        digest.update((value as i16).to_le_bytes());
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Compares what is heard with the kit's digest of every step, and returns where the last one ends.
fn check(song: &PlayableSong, report: &Value, listener: &mut Listener, stop: bool) -> usize {
    let (song, rows) = (song.song(), report["rows"].as_array().unwrap());
    let order = &song.order;
    let (mut at, mut before) = (0, None);
    for (number, row) in rows.iter().enumerate() {
        let end = if stop && number + 1 == rows.len() {
            at + song.join(before, None).unwrap().clip.frames()
        } else {
            let scene = order[number % order.len()];
            let last = stop && number + 2 == rows.len();
            let after = (!last).then(|| order[(number + 1) % order.len()]);
            let step = song.step(before, scene, after).unwrap();
            before = Some(scene);
            at + step.join.frames.len() + step.scene.frames.len()
        };
        listener.hear_to(end);
        assert_eq!(
            pcm(listener, at..end),
            row["pcmSha256"].as_str().unwrap(),
            "step {number}"
        );
        at = end;
    }
    at
}

#[test]
#[ignore = "needs the generated kit"]
fn the_process_plays_the_kits_routes_sample_for_sample() {
    for (report, song) in plays() {
        for block in [64, 441, 4096] {
            check(
                &song,
                &report["route"],
                &mut Listener::new(&song, Ending::StartOver, block),
                false,
            );
        }
    }
}

#[test]
#[ignore = "needs the generated kit"]
fn finish_leaves_through_the_songs_exit_and_then_stays_silent() {
    for (report, song) in plays() {
        println!("{}", report["file"]);
        let order = &song.song().order;
        let nth = |number: usize| order[number % order.len()];
        let first = song.song().step(None, nth(0), Some(nth(1))).unwrap();
        let second = song
            .song()
            .step(Some(nth(0)), nth(1), Some(nth(2)))
            .unwrap();
        let two: usize = [first, second]
            .iter()
            .map(|s| s.join.frames.len() + s.scene.frames.len())
            .sum();
        let mut listener = Listener::new(&song, Ending::StartOver, 512);
        listener.hear_to(two + 1024);
        assert!(!listener.controls.is_finished());
        listener.controls.request_finish();
        let end = check(&song, &report["stoppedRoute"], &mut listener, true);
        listener.hear_to(end + song.song().final_silence_frames + 48_000);
        assert!(
            listener.heard[end * 2..]
                .iter()
                .all(|sample| *sample == 0.0)
        );
        assert!(listener.controls.is_finished());
        // A new process starts over, although the last one was asked to end.
        check(
            &song,
            &report["route"],
            &mut Listener::new(&song, Ending::StartOver, 512),
            false,
        );
    }
}

/// `MINSTREL_LONG_SONG=<a song of 14.7 MiB>` with the kit.
#[test]
#[ignore = "needs a long song"]
fn a_phone_opens_a_long_song() {
    let path = std::env::var_os("MINSTREL_LONG_SONG").expect("MINSTREL_LONG_SONG names a song");
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.len() > 14 << 20);
    let song = open_song_with(&bytes, &PHONE).unwrap();
    let frames = |frames: usize| frames as f64 / 48_000.0;
    let scenes = song.song().scenes.iter();
    let seconds: f64 = scenes.map(|scene| frames(scene.clip.frames())).sum();
    println!("{} bytes, {seconds:.1} s of scenes", bytes.len());
}

/// CRC-32 as ZIP stores it.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// The version 2 song made as loud as 16 bits allow. Every length stays, so the archive only needs new samples,
/// sums and hashes.
fn loud(mut song: Vec<u8>) -> Vec<u8> {
    let hex = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let find = |song: &[u8], what: &[u8], from: usize| {
        song[from..]
            .windows(what.len())
            .position(|at| at == what)
            .map(|at| at + from)
    };
    let (mut hashes, mut at) = (Vec::new(), 0);
    while let Some(riff) = find(&song, b"RIFF", at) {
        let size = u32::from_le_bytes(song[riff + 4..riff + 8].try_into().unwrap()) as usize + 8;
        let (crc, hash) = (
            crc32(&song[riff..riff + size]),
            hex(&song[riff..riff + size]),
        );
        for two in song[riff + 44..riff + size].as_chunks_mut::<2>().0 {
            *two = i16::from_le_bytes(*two).saturating_mul(4).to_le_bytes();
        }
        let member = &song[riff..riff + size];
        hashes.push((
            crc.to_le_bytes(),
            crc32(member).to_le_bytes(),
            hash,
            hex(member),
        ));
        at = riff + size;
    }
    let replace = |song: &mut Vec<u8>, old: &[u8], new: &[u8]| {
        let mut at = 0;
        while let Some(found) = find(song, old, at) {
            song[found..found + new.len()].copy_from_slice(new);
            at = found + new.len();
        }
    };
    let name = find(&song, b"manifest.json", 0).unwrap();
    let start = name + 13;
    let size = u32::from_le_bytes(song[name - 12..name - 8].try_into().unwrap()) as usize;
    let before = crc32(&song[start..start + size]).to_le_bytes();
    for (_, _, old, new) in &hashes {
        replace(&mut song, old.as_bytes(), new.as_bytes());
    }
    let after = crc32(&song[start..start + size]).to_le_bytes();
    replace(&mut song, &before, &after);
    for (old, new, _, _) in &hashes {
        replace(&mut song, old, new);
    }
    song
}

#[test]
#[ignore = "needs the generated kit"]
fn a_loud_song_is_played_as_it_is() {
    let kit =
        PathBuf::from(std::env::var_os("SASPLAY_KIT").expect("SASPLAY_KIT names the kit's folder"));
    let song = open_song(&loud(std::fs::read(kit.join("play-v2.sasplay")).unwrap())).unwrap();
    let order = &song.song().order;
    let step = song.song().step(None, order[0], Some(order[1])).unwrap();
    let written =
        [&step.join, &step.scene].map(|s| &s.clip.samples()[s.frames.start * 2..s.frames.end * 2]);
    let expected: Vec<f32> = written
        .concat()
        .iter()
        .map(|s| f32::from(*s) / 32_768.0)
        .collect();
    assert!(expected.iter().any(|sample| sample.abs() > 0.99));
    let mut listener = Listener::new(&song, Ending::StartOver, 512);
    listener.hear_to(expected.len() / 2);
    assert!(
        listener.heard[..expected.len()] == expected[..],
        "the output is not the song's own samples"
    );
}
