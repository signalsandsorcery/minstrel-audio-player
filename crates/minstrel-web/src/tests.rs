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
    assert_eq!((current_theme(), pending_theme()), (0, 0));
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
    assert_eq!((current_theme(), pending_theme()), (3, 0));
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
    assert_eq!(pending_theme(), 0);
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
    assert_eq!(pending_theme(), 0);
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
