//! The exports as the worklet calls them, one quantum at a time. Each test has its own player: the state is per thread.
use super::*;

const RATE: u32 = 8_000;
/// A bar at 120 bpm, in quanta.
const BAR: usize = 2 * RATE as usize / MAX_FRAMES;

const QUEUED: u32 = 12;
const CHANGE_CANCELLED: u32 = 13;
const ALREADY_PLAYING: u32 = 14;
const UNKNOWN: u32 = 15;

/// The loudest sample of both channels over `quanta`.
fn play(quanta: usize) -> f32 {
    let mut peak = 0.0f32;
    for _ in 0..quanta {
        process(MAX_FRAMES);
        STATE.with_borrow(|s| {
            let runner = &s.as_ref().expect("started").runner;
            for ch in 0..2 {
                let out = runner.planar_out_channel(ch, MAX_FRAMES).unwrap();
                peak = out.iter().fold(peak, |m, v| m.max(v.abs()));
            }
        });
    }
    peak
}

/// The code of the one answer that came since `before`.
fn answered(before: u32, now: u32) -> u32 {
    assert_eq!(now >> 8, (before >> 8) + 1, "one answer more");
    now & 0xff
}

fn ask(theme: u32) -> u32 {
    let before = scene_report();
    trigger_theme(theme);
    assert_eq!(scene_report(), before, "answered by the next block");
    play(1);
    answered(before, scene_report())
}

#[test]
fn before_the_start_every_export_answers_and_nothing_sounds() {
    process(MAX_FRAMES);
    trigger_theme(2);
    stay();
    withdraw_stay();
    set_gain_db(-6.0);
    set_paused(true);
    assert!(output_ptr(0).is_null());
    assert_eq!((scene_report(), stay_report()), (0, 0));
    assert_eq!((current_theme(), pending_theme()), (NO_SCENE, NO_SCENE));
    assert_eq!((pending_by(), pending_song_frame()), (0, -1.0));
    assert!(!stay_held());
    assert_eq!((meter_peak(), meter_rms()), (0.0, 0.0));
}

#[test]
fn a_started_song_sounds_on_two_channels_and_loops() {
    assert!(start(RATE));
    assert!(!output_ptr(0).is_null() && !output_ptr(1).is_null());
    assert_ne!(output_ptr(0), output_ptr(1));
    assert!(output_ptr(2).is_null());
    for bar in 0..5 {
        assert!(play(BAR) > 0.05, "bar {bar}");
        assert_eq!(current_theme(), 1);
    }
    assert!(meter_peak() > 0.0 && meter_rms() > 0.0);
    assert!(meter_rms() <= meter_peak());
}

#[test]
fn a_block_longer_than_the_buffer_is_cut_to_it() {
    assert!(start(RATE));
    process(usize::MAX);
    process(0);
    assert!(play(BAR) > 0.05);
}

#[test]
fn a_rate_out_of_range_still_starts() {
    for rate in [0, u32::MAX] {
        assert!(start(rate), "{rate}");
        play(4);
        assert_eq!(current_theme(), 1);
    }
}

#[test]
fn a_scene_asked_for_comes_at_the_bar_through_its_bridge() {
    assert!(start(RATE));
    play(BAR / 2);
    assert_eq!(ask(3), QUEUED);
    assert_eq!((current_theme(), pending_theme()), (1, 3));
    play(BAR / 4);
    assert_eq!(pending_theme(), 3, "not before the bar");
    // The rest of this bar, the bridge's one, and a bit.
    play(2 * BAR);
    assert_eq!((current_theme(), pending_theme()), (3, NO_SCENE));
    assert!(play(BAR) > 0.05);
}

#[test]
fn every_scene_request_is_answered() {
    assert!(start(RATE));
    play(4);
    assert_eq!(ask(1), ALREADY_PLAYING);
    assert_eq!(ask(9), UNKNOWN);
    assert_eq!(ask(2), QUEUED);
    assert_eq!(ask(1), CHANGE_CANCELLED);
    assert_eq!(pending_theme(), NO_SCENE);
    play(3 * BAR);
    assert_eq!(current_theme(), 1, "the change was taken back");
}

#[test]
fn a_stay_takes_the_change_back_and_can_be_withdrawn() {
    assert!(start(RATE));
    play(4);
    assert_eq!(ask(2), QUEUED);
    let before = stay_report();
    stay();
    play(1);
    let code = answered(before, stay_report());
    assert!((1..=4).contains(&code), "done: {code}");
    assert_eq!(pending_theme(), NO_SCENE);
    assert!(stay_held());
    let before = stay_report();
    withdraw_stay();
    play(1);
    let code = answered(before, stay_report());
    assert!((1..=4).contains(&code), "done: {code}");
    assert!(!stay_held());
}

#[test]
fn a_pause_is_silent_and_holds_the_place() {
    assert!(start(RATE));
    play(4);
    assert_eq!(ask(2), QUEUED);
    set_paused(true);
    play(BAR / 4);
    assert_eq!(play(4 * BAR), 0.0);
    assert_eq!((current_theme(), pending_theme()), (1, 2));
    set_paused(false);
    assert!(play(BAR / 4) > 0.05);
    play(2 * BAR);
    assert_eq!(current_theme(), 2);
}

#[test]
fn the_gain_is_in_decibels() {
    assert!(start(RATE));
    play(2 * BAR);
    let full = play(2 * BAR);
    set_gain_db(-20.0);
    play(2 * BAR);
    let ratio = play(2 * BAR) / full;
    assert!((ratio - 0.1).abs() < 0.005, "{ratio}");
}

#[test]
fn sasplay_rejects_null_empty_and_invalid_bytes() {
    // SAFETY: Null pointer and empty length are handled safely.
    assert_eq!(unsafe { start_sasplay(core::ptr::null(), 0, false) }, 0);
    // SAFETY: Null pointer with nonzero length is rejected before reading.
    assert_eq!(unsafe { start_sasplay(core::ptr::null(), 16, false) }, 0);
    let bad = b"not a sasplay zip";
    let ptr = alloc_bytes(bad.len());
    assert!(!ptr.is_null());
    // SAFETY: `ptr` holds `bad.len()` writable bytes from `alloc_bytes`.
    unsafe {
        core::ptr::copy_nonoverlapping(bad.as_ptr(), ptr, bad.len());
        assert_eq!(start_sasplay(ptr, bad.len(), false), 0);
        free_bytes(ptr, bad.len());
    }
    assert_eq!(scene_count(), 0);
    assert_eq!(theme_of_scene(0), -1);
}

#[test]
fn sasplay_opens_renders_and_switches_scenes_interactively() {
    let song_bytes = include_bytes!("../../minstrel-engine/tests/two-scenes.sasplay");
    let ptr = alloc_bytes(song_bytes.len());
    assert!(!ptr.is_null());
    // SAFETY: `ptr` was allocated with `song_bytes.len()` bytes via `alloc_bytes`.
    let count = unsafe {
        core::ptr::copy_nonoverlapping(song_bytes.as_ptr(), ptr, song_bytes.len());
        let n = start_sasplay(ptr, song_bytes.len(), true);
        free_bytes(ptr, song_bytes.len());
        n
    };
    assert_eq!(count, 2);
    assert_eq!(scene_count(), 2);
    let t0 = theme_of_scene(0);
    let t1 = theme_of_scene(1);
    assert!(t0 >= 0);
    assert!(t1 >= 0);
    assert_ne!(t0, t1);
    assert_eq!(theme_of_scene(99), -1);

    assert!(play(16) > 0.0);
    assert_eq!(current_theme(), t0 as u32);

    let before = scene_report();
    trigger_theme(t1 as u32);
    play(1);
    let code = answered(before, scene_report());
    assert_eq!(code, QUEUED);
    assert_eq!(pending_theme(), t1 as u32);

    // Stay withdraws the pending scene change cleanly.
    let before_stay = stay_report();
    stay();
    play(1);
    let stay_code = answered(before_stay, stay_report());
    assert!((1..=11).contains(&stay_code), "stay_code={stay_code}");
    withdraw_stay();
    play(1);

    assert!(!is_finished());
    finish();
    play(1);
}

#[test]
fn web_charm_harness_runs_beatrify_voice_hostile_stall_and_original_mix_bypass() {
    let song_bytes = include_bytes!("../../minstrel-engine/tests/two-scenes.sasplay");
    let ptr = alloc_bytes(song_bytes.len());
    assert!(!ptr.is_null());
    // SAFETY: `ptr` holds `song_bytes.len()` writable bytes from `alloc_bytes`.
    let count = unsafe {
        core::ptr::copy_nonoverlapping(song_bytes.as_ptr(), ptr, song_bytes.len());
        let n = start_sasplay(ptr, song_bytes.len(), true);
        free_bytes(ptr, song_bytes.len());
        n
    };
    assert_eq!(count, 2);
    assert_eq!(charm_badge(), 0, "ORIGINAL MIX by default");

    // 1. Beatrify active -> badge is CHARM ACTIVE (1) and output is finite.
    set_charm_mode(1);
    assert_eq!(charm_badge(), 1);
    process(MAX_FRAMES);
    // SAFETY: `output_ptr` returns `MAX_FRAMES` valid `f32` samples after `start_sasplay`.
    let beatrify_first = unsafe { *output_ptr(0) };
    assert!(beatrify_first.is_finite());

    // 2. Voice Overlay, Pocket Dub (familiar-charm-abi), and Deep Work Focus (familiar-charm-abi) all stay CHARM ACTIVE (1).
    for mode in [2, 4, 5] {
        set_charm_mode(mode);
        process(MAX_FRAMES);
        assert_eq!(charm_badge(), 1, "mode {mode} must report CHARM ACTIVE");
    }

    // 2b. Macro dials: Pocket Dub (3 dials) and Deep Work Focus (2 dials) update live, clamp, reject NaN, and reset.
    set_charm_mode(4);
    assert_eq!(charm_macro_count(), 3);
    let default_send = charm_macro_value(0);
    assert!((0.42..0.44).contains(&default_send));
    assert!(set_charm_macro(0, 0.9));
    assert!((charm_macro_value(0) - 0.9).abs() < 1e-6);
    assert!(!set_charm_macro(0, f32::NAN));
    assert!(!set_charm_macro(3, 0.5));
    reset_charm_macros();
    assert!((charm_macro_value(0) - default_send).abs() < 1e-6);

    set_charm_mode(5);
    assert_eq!(charm_macro_count(), 2);
    assert!(set_charm_macro(1, 0.15));
    assert!((charm_macro_value(1) - 0.15).abs() < 1e-6);
    assert_eq!(charm_macro_value(2), -1.0);

    // 3. Hostile Stall -> sheds immediately onto CHARM SHED (2) / BypassDsp (3) with 0 NaNs!
    set_charm_mode(3);
    for _ in 0..32 {
        process(MAX_FRAMES);
        for ch in 0..2 {
            // SAFETY: `output_ptr(ch)` points to `MAX_FRAMES` valid `f32` values.
            let slice = unsafe { core::slice::from_raw_parts(output_ptr(ch), MAX_FRAMES) };
            assert!(slice.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        }
    }
    assert_eq!(charm_badge(), 2, "CHARM SHED when over budget / NaN");
    assert_eq!(charm_quality_tier(), 3, "BypassDsp");
    assert!(charm_protected_blocks() >= 20);

    // 3b. Mend the Charm: choosing a healthy Charm (Beatrify) resets fault/cooldown so it is CHARM ACTIVE right away.
    set_charm_mode(1);
    process(MAX_FRAMES);
    assert_eq!(
        charm_badge(),
        1,
        "healthy Charm returns immediately after HostileStall"
    );
    assert_eq!(charm_quality_tier(), 0, "Full quality tier restored");

    // 4. 50 ms Original Mix bypass -> badge immediately reports ORIGINAL MIX (0) and ramps back to passthrough.
    set_charm_original_mix(true);
    assert_eq!(charm_badge(), 0);
    for _ in 0..32 {
        process(MAX_FRAMES);
    }
}

#[test]
fn runepact_v1_open_sasplay_opens_renders_and_switches_scenes() {
    let song_bytes = include_bytes!("../../minstrel-engine/tests/two-scenes-v1.sasplay");
    let ptr = alloc_bytes(song_bytes.len());
    assert!(!ptr.is_null());
    // SAFETY: `ptr` holds `song_bytes.len()` writable bytes from `alloc_bytes`.
    let count = unsafe {
        core::ptr::copy_nonoverlapping(song_bytes.as_ptr(), ptr, song_bytes.len());
        let n = start_sasplay(ptr, song_bytes.len(), true);
        free_bytes(ptr, song_bytes.len());
        n
    };
    assert_eq!(count, 2);
    assert_eq!(scene_count(), 2);
    let t0 = theme_of_scene(0);
    let t1 = theme_of_scene(1);
    assert!(t0 >= 0 && t1 >= 0 && t0 != t1);

    assert!(play(16) > 0.0);
    assert_eq!(current_theme(), t0 as u32);

    let before = scene_report();
    trigger_theme(t1 as u32);
    play(1);
    let code = answered(before, scene_report());
    assert_eq!(code, QUEUED);
    assert_eq!(pending_theme(), t1 as u32);
}

#[test]
fn the_page_reads_what_is_heard_one_latency_behind() {
    let read = || {
        let clock = STATE.with_borrow(|s| s.as_ref().map(|st| st.clock));
        clock.expect("started")
    };
    assert!(presentation_ptr().is_null());
    assert!(start(48_000));
    set_output_latency_frames(300);
    for _ in 0..10 {
        process(128);
    }
    assert!(!presentation_ptr().is_null());
    let clock = read();
    assert_eq!(
        clock[..6],
        [48_000.0, 1280.0, 300.0, 6_250_000.0, 1.0, 852.0]
    );
    assert_eq!(clock[6..9], [852.0, 1.0, 17_750_000.0]);
    assert!(clock[9] > 0.0);
}

#[test]
fn a_charm_that_the_artist_does_not_allow_is_not_offered_and_not_heard() {
    let song = include_bytes!("../../minstrel-engine/tests/two-scenes-v1.sasplay");
    let mut song = runepact_container::open_sasplay_archive(song, &[]).unwrap();
    song.members.remove("manifest.json");
    song.work.pact.allow_overlay_audio = false;
    let song = runepact_container::write_sasplay_archive(&song.work, &song.members).unwrap();
    // SAFETY: `song` is valid for the whole call.
    assert_eq!(unsafe { start_sasplay(song.as_ptr(), song.len(), true) }, 2);
    let allowed: Vec<u32> = (0..=5).filter(|&mode| charm_allowed(mode)).collect();
    assert_eq!(allowed, [0, 3, 4, 5]);
    set_charm_mode(1);
    assert_eq!(charm_badge(), 0, "Beatrify is refused");
    set_charm_mode(4);
    assert_eq!(charm_badge(), 1, "Pocket Dub is allowed");
}
