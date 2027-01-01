//! One song from bytes to a real AAudio stream, on a device or an emulator.
//! `MINSTREL_LONG_SONG=<song> cargo test --target x86_64-linux-android --features android-jni --test device_song`.
#![cfg(all(target_os = "android", feature = "android-jni"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use aethergate::{Direction, Host, OpenRequest, Want};
use aethergate_android::{AndroidAudioConfig, AndroidHost};
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, RATE, open_song};

fn resident_kib(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with(field)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn a_song_opens_and_plays_on_the_device() {
    let path = std::env::var_os("MINSTREL_LONG_SONG").expect("MINSTREL_LONG_SONG names a song");
    let bytes = std::fs::read(path).unwrap();
    let before = Instant::now();
    let song = open_song(&bytes).unwrap();
    let opened = before.elapsed();
    let mut request = OpenRequest::new(Direction::Output);
    request.rate = Want::Require(RATE);
    let host = AndroidHost::new(AndroidAudioConfig::default());
    let controls = Arc::new(MinstrelControls::default());
    let process = song.start(Ending::StartOver, Arc::clone(&controls));
    let stream = host.open(&request, Box::new(process)).unwrap();
    let started = before.elapsed();
    let counted = Instant::now();
    std::thread::sleep(Duration::from_secs(3));
    let heard = stream.counters().read();
    let real = counted.elapsed().as_secs_f64();
    assert!(!stream.is_stopped() && !stream.is_poisoned());
    assert_eq!(heard.panics, 0);
    let seconds = heard.frames as f64 / f64::from(RATE);
    assert!(
        (seconds - real).abs() < 0.5,
        "{seconds} s played in {real} s"
    );
    assert!(controls.current_theme().is_some());
    // What is heard lies behind what was rendered by the way to the speaker, and moves with the time.
    let first = controls.presentation();
    std::thread::sleep(Duration::from_secs(1));
    let second = controls.presentation();
    assert!(first.latency_known && second.latency_known);
    let behind = (second.rendered_frames - second.audible_frame) as f64 / f64::from(RATE);
    assert!((0.005..1.0).contains(&behind), "heard {behind} s late");
    let heard_ns = second.presentation_time_ns - first.presentation_time_ns;
    let passed_ns = second.host_ns - first.host_ns;
    assert!(
        heard_ns.abs_diff(passed_ns) < 200_000_000,
        "{heard_ns} ns heard in {passed_ns} ns"
    );
    println!("heard {behind:.3} s behind, {heard_ns} ns of it in {passed_ns} ns");
    println!(
        "opened in {opened:?}, stream after {started:?}, {seconds:.2} s played in {real:.2} s, {} calls, peak {} KiB",
        heard.callbacks,
        resident_kib("VmHWM:")
    );
    stream.close();
}
