//! A version 3 song from bytes to sound: `two-scenes.sasplay` is `play-large-two-scenes.sasplay` of the format's
//! conformance kit. What should be heard is put together here from the reader's steps, without the director.

mod listener;

use listener::Listener;
use minstrel_engine::song::{Ending, Limits, PHONE, PlayableSong, open_song, open_song_with};
use minstrel_engine::{ComingBy, SceneCode, StayCode};
use runepact_reader::{Code, Span};
use serde_json::{Value, json};

const BYTES: &[u8] = include_bytes!("two-scenes.sasplay");

fn song() -> PlayableSong {
    open_song(BYTES).unwrap()
}

/// The song's own samples of a span.
fn samples(span: &Span) -> &[i16] {
    &span.clip.samples()[span.frames.start * 2..span.frames.end * 2]
}

/// Samples as the process puts them out.
fn output(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|s| f32::from(*s) / 32_768.0).collect()
}

/// The scenes `route` names, from silence, each through its own join. With `end`, the exit and the final silence too.
fn expected(playable: &PlayableSong, route: &[usize], after: Option<usize>, end: bool) -> Vec<i16> {
    let song = playable.song();
    let (mut heard, mut before) = (Vec::new(), None);
    for (at, &scene) in route.iter().enumerate() {
        let next = route.get(at + 1).copied().or(after);
        let step = song.step(before, scene, next).unwrap();
        heard.extend_from_slice(samples(&step.join));
        heard.extend_from_slice(samples(&step.scene));
        before = Some(scene);
    }
    if end {
        heard.extend_from_slice(song.join(before, None).unwrap().clip.samples());
        heard.extend(std::iter::repeat_n(0, song.final_silence_frames * 2));
    }
    heard
}

/// Which frame differs first is what a failure should say, not a million samples.
fn same(heard: &[f32], expected: &[i16]) {
    let expected = output(expected);
    assert!(heard.len() >= expected.len());
    let wrong = expected.iter().zip(heard).position(|(a, b)| a != b);
    assert_eq!(
        wrong.map(|sample| sample / 2),
        None,
        "the first wrong frame"
    );
}

#[test]
fn a_song_plays_whole_and_ends() {
    let song = song();
    let whole = expected(&song, &song.song().order, None, true);
    assert_eq!(song.frames(), whole.len() as u64 / 2);
    for block in [1, 64, 441, 4096] {
        let mut listener = Listener::new(&song, Ending::Stop, block);
        listener.hear_to(whole.len() / 2 - block);
        assert!(!listener.controls.is_finished());
        listener.hear_to(whole.len() / 2);
        assert!(listener.controls.is_finished());
        listener.hear_to(whole.len() / 2 + 9600);
        same(&listener.heard, &whole);
        assert!(listener.heard[whole.len()..].iter().all(|s| *s == 0.0));
    }
}

/// Two scenes at 89 BPM with a four-bar bridge between them, made with the format's own packer
/// (`conformance/generator/large_archive.py`, `--bridges`): longer than any transition of a plain song may be.
#[test]
fn a_bridge_longer_than_half_a_million_frames_plays_whole() {
    let song = open_song(include_bytes!("long-bridge.sasplay")).unwrap();
    let bridge = song.song().join(Some(0), Some(1)).unwrap();
    assert_eq!(bridge.clip.samples().len() / 2, 517_753);
    let whole = expected(&song, &song.song().order, None, true);
    let mut listener = Listener::new(&song, Ending::Stop, 441);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
    assert!(listener.controls.is_finished());
}

#[test]
fn a_song_that_starts_over_ends_when_asked() {
    let song = song();
    let mut listener = Listener::new(&song, Ending::StartOver, 256);
    let round = expected(&song, &[0, 1, 0, 1], Some(0), false);
    listener.hear_to(round.len() / 2 + 4800);
    same(&listener.heard, &round);
    listener.controls.request_finish();
    let whole = expected(&song, &[0, 1, 0, 1, 0], None, true);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
    assert!(listener.controls.is_finished());
}

#[test]
fn a_scene_asked_for_comes_through_its_own_join() {
    let song = song();
    let mut listener = Listener::new(&song, Ending::Stop, 128);
    let second = expected(&song, &[0], Some(1), false).len() / 2 + 4800;
    listener.hear_to(second);
    assert_eq!(listener.controls.current_theme(), song.theme(1));
    // The arrangement would end here; the listener goes back to the first scene.
    let first = song.theme_of_scene(0).unwrap();
    listener.controls.request_theme(first);
    listener.hear_to(second + 256);
    assert_eq!(listener.controls.scene_report().code, SceneCode::Queued);
    assert_eq!(listener.controls.pending_change(), Some(first));
    // The second scene is left where its own samples end.
    let coming = listener.controls.coming();
    let leaves = expected(&song, &[0, 1], Some(0), false).len() as u64 / 2;
    assert_eq!(coming.by, ComingBy::Listener);
    assert_eq!(coming.song_frame, Some(leaves));
    let whole = expected(&song, &[0, 1, 0, 1], None, true);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
}

#[test]
fn the_song_says_when_it_goes_on_by_itself() {
    let song = song();
    let mut listener = Listener::new(&song, Ending::Stop, 128);
    let intro = song
        .song()
        .step(None, 0, Some(1))
        .unwrap()
        .join
        .frames
        .len();
    listener.hear_to(intro + 128);
    let coming = listener.controls.coming();
    let leaves = expected(&song, &[0], Some(1), false).len() as u64 / 2;
    assert_eq!(coming.by, ComingBy::Arrangement);
    assert_eq!(coming.song_frame, Some(leaves));
    assert_eq!(listener.controls.pending_change(), song.theme(1));

    // The end is a change too, but no scene.
    listener.controls.request_finish();
    listener.hear_to(intro + 256);
    assert_eq!(listener.controls.coming().by, ComingBy::Listener);
    assert_eq!(listener.controls.pending_change(), None);
}

#[test]
fn a_song_begins_at_the_place_that_is_chosen() {
    let song = song();
    // The entrance of the second scene, which the arrangement never plays, and the scene from there on.
    let second = song.starting_at(1).unwrap();
    let whole = expected(&song, &[1], None, true);
    assert_eq!(second.frames(), whole.len() as u64 / 2);
    let mut listener = Listener::new(&second, Ending::Stop, 128);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
    assert!(listener.controls.is_finished());

    // Round and round it goes on as the arrangement does, from its first scene.
    let mut listener = Listener::new(&second, Ending::StartOver, 128);
    let round = expected(&song, &[1, 0, 1, 0], Some(1), false);
    listener.hear_to(round.len() / 2);
    same(&listener.heard, &round);

    // The first place is the song as it was, and there is no third.
    assert_eq!(second.starting_at(0).unwrap().frames(), song.frames());
    assert!(song.starting_at(2).is_none());
}

#[test]
fn stay_repeats_the_artists_passage_once() {
    let song = song();
    let stay = song.song().stay.clone().unwrap();
    assert_eq!(stay.place, 0);
    let step = song.song().step(None, 0, Some(1)).unwrap();
    // The passage's end, on the song's clock.
    let end = step.join.frames.len() + stay.frames.end - step.scene.frames.start;
    let mut whole = expected(&song, &[0, 1], None, true);
    let passage = &song.song().scenes[0].clip.samples()[stay.frames.start * 2..stay.frames.end * 2];
    whole.splice(end * 2..end * 2, passage.iter().copied());

    let mut listener = Listener::new(&song, Ending::Stop, 128);
    listener.hear_to(4800);
    listener.controls.request_stay();
    listener.hear_to(9600);
    assert_eq!(listener.controls.stay_report().code, StayCode::Held);
    listener.hear_to(end + 4800);
    listener.controls.request_stay();
    listener.hear_to(end + 9600);
    assert_eq!(listener.controls.stay_report().code, StayCode::Spent);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
    assert!(listener.controls.is_finished());
}

#[test]
fn a_song_is_never_turned_up() {
    let song = song();
    let whole = expected(&song, &[0], Some(1), false);
    let mut listener = Listener::new(&song, Ending::Stop, 512);
    listener.controls.set_gain_db(12.0);
    listener.hear_to(whole.len() / 2);
    same(&listener.heard, &whole);
}

#[test]
fn a_damaged_song_and_one_over_the_hosts_limits_are_refused() {
    let mut damaged = BYTES.to_vec();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 1;
    assert!(open_song(&damaged).is_err());
    let small = Limits {
        stored_bytes: BYTES.len() as u64 - 1,
        ..PHONE
    };
    assert!(open_song_with(BYTES, &PHONE).is_ok());
    let refusal = open_song_with(BYTES, &small).unwrap_err();
    assert_eq!(refusal.code.unwrap().as_str(), "SONG_OVER_PLAYER_LIMIT");
}

/// CRC-32 as ZIP stores it.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// The song with its manifest changed, keeping stored ZIP members in v3 hands-off play order.
fn edited(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    use std::collections::{BTreeMap, BTreeSet};

    let word = |bytes: &[u8], at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let half = |bytes: &[u8], at: usize| u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());

    let end = BYTES.len() - 22;
    let mut directory = word(BYTES, end + 16) as usize;
    let mut members: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    while directory < end {
        let name_len = usize::from(half(BYTES, directory + 28));
        let extra_len = usize::from(half(BYTES, directory + 30));
        let comment_len = usize::from(half(BYTES, directory + 32));
        let size = word(BYTES, directory + 24) as usize;
        let local_off = word(BYTES, directory + 42) as usize;
        let name = std::str::from_utf8(&BYTES[directory + 46..directory + 46 + name_len]).unwrap();
        let local_name_len = usize::from(half(BYTES, local_off + 26));
        let local_extra_len = usize::from(half(BYTES, local_off + 28));
        let data_off = local_off + 30 + local_name_len + local_extra_len;
        members.insert(name.to_owned(), BYTES[data_off..data_off + size].to_vec());
        directory += 46 + name_len + extra_len + comment_len;
    }

    let mut manifest_val: Value =
        serde_json::from_slice(members.get("manifest.json").unwrap()).unwrap();
    edit(&mut manifest_val);
    let manifest_bytes = manifest_val.to_string().into_bytes();
    members.insert("manifest.json".to_owned(), manifest_bytes);

    let endpoint = |v: &Value| -> Option<String> {
        (v["kind"].as_str() == Some("scene")).then(|| v["sceneId"].as_str().unwrap().to_owned())
    };
    let mut joins: BTreeMap<(Option<String>, Option<String>), String> = BTreeMap::new();
    for row in manifest_val["edits"]["treatments"].as_array().unwrap() {
        joins.insert(
            (endpoint(&row["from"]), endpoint(&row["to"])),
            row["overlapAsset"].as_str().unwrap().to_owned(),
        );
    }
    let scenes = manifest_val["song"]["scenes"].as_object().unwrap();
    let assets = manifest_val["assets"].as_object().unwrap();
    let mut route: Vec<Option<String>> = vec![None];
    for row in manifest_val["song"]["arrangement"].as_array().unwrap() {
        route.push(Some(row["scene"].as_str().unwrap().to_owned()));
    }
    route.push(None);

    let mut order: Vec<String> = vec!["manifest.json".to_owned()];
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for pair in route.windows(2) {
        if let Some(join_asset) = joins.get(&(pair[0].clone(), pair[1].clone())) {
            let path = assets[join_asset]["path"].as_str().unwrap().to_owned();
            if seen.insert(path.clone()) {
                order.push(path);
            }
        }
        if let Some(scene_id) = &pair[1] {
            let scene_asset = scenes[scene_id]["asset"].as_str().unwrap();
            let path = assets[scene_asset]["path"].as_str().unwrap().to_owned();
            if seen.insert(path.clone()) {
                order.push(path);
            }
        }
    }
    let mut rest: Vec<String> = assets
        .values()
        .map(|a| a["path"].as_str().unwrap().to_owned())
        .filter(|p| seen.insert(p.clone()))
        .collect();
    rest.sort_unstable();
    order.extend(rest);

    let mut zip = Vec::new();
    let mut cd = Vec::new();
    for name in &order {
        let data = &members[name];
        let crc = crc32(data);
        let len = data.len() as u32;
        let nlen = name.len() as u16;
        let local_off = zip.len() as u32;

        zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&nlen.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&nlen.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&local_off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = zip.len() as u32;
    let cd_len = cd.len() as u32;
    let count = order.len() as u16;
    zip.extend_from_slice(&cd);
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&cd_len.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

/// The song with its two scenes in turn, `steps` of them.
fn with_steps(steps: usize) -> Vec<u8> {
    edited(|manifest| {
        let first = manifest["song"]["arrangement"][0]["instance"].clone();
        manifest["song"]["arrangement"] = (0..steps)
            .map(|at| {
                let instance = if at == 0 {
                    first.clone()
                } else {
                    json!(format!("step-{at}"))
                };
                json!({"instance": instance, "scene": (if at % 2 == 0 { "a" } else { "b" })})
            })
            .collect();
    })
}

/// The longest arrangement the player holds opens and plays on from step to step. A longer one is refused before its
/// graph is built.
#[test]
fn an_arrangement_of_more_steps_than_the_player_holds_is_refused() {
    let bytes = with_steps(256);
    let start = std::time::Instant::now();
    let most = open_song(&bytes).unwrap();
    println!("256 steps: opened in {:?}", start.elapsed());
    assert_eq!(most.places().len(), 256);
    let mut listener = Listener::new(&most, Ending::Stop, 4096);
    let three = expected(&most, &[0, 1, 0], Some(1), false);
    listener.hear_to(three.len() / 2);
    same(&listener.heard, &three);
    assert!(most.frames() > 255 * 383_520);
    for steps in [257, 20_000] {
        let refused = open_song(&with_steps(steps)).unwrap_err();
        assert_eq!(refused.code, Some(Code::SongOverPlayerLimit), "{refused}");
        assert!(refused.message.starts_with("steps: "), "{refused}");
    }
}

/// The first scene twice and then the second. The first scene meets itself at frame 288,000 and goes on to the second at
/// 383,520, so it plays on past the place where a Stay could take it back.
#[test]
fn a_stay_pressed_after_the_place_to_go_round_is_too_late_and_the_song_plays_on() {
    let bytes = edited(|manifest| {
        let song = manifest["song"]["arrangement"].as_array_mut().unwrap();
        song.insert(1, json!({"instance": "again", "scene": "a"}));
        let treatments = manifest["edits"]["treatments"].as_array_mut().unwrap();
        let mut round = treatments
            .iter()
            .find(|t| t["overlapAsset"] == "b-to-a")
            .unwrap()
            .clone();
        round["from"]["sceneId"] = json!("a");
        round["sourceAsset"] = json!("clip-a");
        round["sourceTrim"] = json!([288_000, 384_000]);
        round["destinationTrim"] = json!([0, 96_000]);
        // Eight seconds of the other scene, because a join is at least as long as what it takes from its scenes.
        round["overlapAsset"] = json!("clip-b");
        treatments.push(round);
    });
    let song = open_song(&bytes).unwrap();
    let whole = expected(&song, &[0, 0, 1], None, true);
    let first = expected(&song, &[0], Some(0), false).len() / 2;
    // The second visit has no passage of the artist's, so its Stay takes the way round.
    let round = 384_000 + 288_000 - 96_000;
    for (press, answer) in [
        (first + round - 20_000, StayCode::Held),
        (first + round + 20_000, StayCode::TooLate),
    ] {
        let mut listener = Listener::new(&song, Ending::Stop, 128);
        listener.hear_to(press);
        listener.controls.request_stay();
        listener.hear_to(press + 256);
        assert_eq!(listener.controls.stay_report().code, answer);
        let expected = match answer {
            StayCode::Held => expected(&song, &[0, 0, 0, 1], None, true),
            _ => whole.clone(),
        };
        listener.hear_to(expected.len() / 2);
        same(&listener.heard, &expected);
    }
}
