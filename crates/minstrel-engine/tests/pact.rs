//! What a song's artist does not allow, no charm does: every way to open a song tells it, and the runtime obeys.

use minstrel_engine::charm_host::{CharmBadge, CharmMode, CharmRuntime};
use minstrel_engine::song::{ArtistPact, default_limits};
use minstrel_engine::song::{open_arriving_song, open_song, open_streaming_song};
use runepact_container::{open_sasplay_archive, write_sasplay_archive};

const CHARMS: [CharmMode; 5] = [
    CharmMode::Beatrify,
    CharmMode::VoiceOverlay,
    CharmMode::HostileStall,
    CharmMode::PocketDub,
    CharmMode::DeepWorkFocus,
];

fn song(pact: &ArtistPact) -> Vec<u8> {
    let mut song = open_sasplay_archive(include_bytes!("two-scenes-v1.sasplay"), &[]).unwrap();
    song.members.remove("manifest.json");
    song.work.pact = pact.clone();
    write_sasplay_archive(&song.work, &song.members).unwrap()
}

/// A second of a quiet tone through the runtime, in blocks of 128.
fn second(runtime: &mut CharmRuntime, level: f32) -> (Vec<f32>, Vec<f32>) {
    let dry: Vec<f32> = (0..96_000)
        .map(|n| level * (n as f32 * 0.01).sin())
        .collect();
    let mut heard = dry.clone();
    for block in heard.chunks_mut(256) {
        runtime.process_interleaved_in_place(block);
    }
    (dry, heard)
}

#[test]
fn every_way_to_open_a_song_tells_what_its_artist_allows() {
    let pact = ArtistPact {
        allow_overlay_audio: false,
        locked_harmony: true,
        ..ArtistPact::default()
    };
    let bytes: &'static [u8] = song(&pact).leak();
    assert_eq!(open_song(bytes).unwrap().pact(), &pact);
    let streamed = open_streaming_song(bytes, 1 << 20).unwrap();
    assert_eq!(streamed.pact(), &pact);
    let (arriving, _) = open_arriving_song(bytes, &default_limits()).unwrap();
    assert_eq!(arriving.pact(), &pact);

    // A song of format 3 has no word for it.
    let old = open_song(include_bytes!("two-scenes.sasplay")).unwrap();
    assert_eq!(old.pact(), &ArtistPact::default());
}

#[test]
fn a_charm_that_is_not_allowed_changes_no_sample() {
    use CharmMode::{Beatrify, DeepWorkFocus, HostileStall, PocketDub, VoiceOverlay};
    let all = ArtistPact::default();
    for (pact, refused) in [
        (all.clone(), &[][..]),
        (
            ArtistPact {
                allow_overlay_audio: false,
                ..all.clone()
            },
            &[Beatrify, VoiceOverlay],
        ),
        (
            ArtistPact {
                allow_master_processing: false,
                ..all.clone()
            },
            &[HostileStall, PocketDub, DeepWorkFocus],
        ),
        (
            // No charm here steers or changes the harmony.
            ArtistPact {
                allow_traversal_steering: false,
                locked_harmony: true,
                ..all
            },
            &[],
        ),
    ] {
        for mode in CHARMS {
            let mut runtime = CharmRuntime::new(48_000, 128);
            runtime.set_pact(&pact);
            let allowed = !refused.contains(&mode);
            assert_eq!(runtime.allows(mode), allowed, "{mode:?}");
            assert_eq!(runtime.set_mode(mode), allowed, "{mode:?}");
            let (dry, heard) = second(&mut runtime, 0.3);
            if allowed {
                assert_eq!(runtime.mode(), mode);
            } else {
                assert_eq!(runtime.badge(), CharmBadge::OriginalMix);
                assert!(heard == dry, "{mode:?} was heard");
            }
        }
    }
}

#[test]
fn a_charm_that_plays_goes_off_when_the_next_song_does_not_allow_it() {
    let mut runtime = CharmRuntime::new(48_000, 128);
    runtime.set_mode(CharmMode::PocketDub);
    second(&mut runtime, 0.3);
    assert_eq!(runtime.badge(), CharmBadge::CharmActive);
    runtime.set_pact(&ArtistPact {
        allow_master_processing: false,
        ..ArtistPact::default()
    });
    assert_eq!(runtime.badge(), CharmBadge::OriginalMix);
    second(&mut runtime, 0.3); // it fades out
    let (dry, heard) = second(&mut runtime, 0.3);
    assert!(heard == dry);
}

#[test]
fn a_charm_that_is_switched_off_fades_out_itself_and_no_other_is_heard() {
    let mut runtime = CharmRuntime::new(48_000, 128);
    runtime.set_mode(CharmMode::PocketDub);
    second(&mut runtime, 0.0);
    runtime.set_mode(CharmMode::None);
    // An echo of silence is silence. The beat of Beatrify is not, and it was heard here.
    let (_, heard) = second(&mut runtime, 0.0);
    assert!(heard.iter().all(|sample| *sample == 0.0));
}
