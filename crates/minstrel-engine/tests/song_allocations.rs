//! A song's audio callback allocates and frees nothing, whatever a listener asks for. One test only: the count is the
//! whole process's.

mod one_scene;

use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, PHONE, RATE, open_arriving_song, open_song};
use runecraft_rt::alloc_guard::{GuardedAlloc, allocation_count};

#[global_allocator]
static GUARD: GuardedAlloc = GuardedAlloc;

#[test]
fn the_callback_of_a_song_allocates_nothing() {
    let counted = allocation_count();
    drop(std::hint::black_box(Box::new(1)));
    assert!(allocation_count() > counted, "nothing is counted");

    let song = open_song(include_bytes!("two-scenes.sasplay")).unwrap();
    let controls = Arc::new(MinstrelControls::default());
    let process = song.start(Ending::StartOver, Arc::clone(&controls));
    let mut offline = Offline::new(RATE, 2, 128, Box::new(process));
    let mut block = [0.0; 256];
    offline.render(&mut block);

    let before = allocation_count();
    let mut places = 0;
    let mut last = controls.current_theme();
    // Two minutes: scene requests, Stay, its withdrawal, joins, and at last the end.
    for number in 0..45_000 {
        match number % 1000 {
            100 => controls.request_stay(),
            300 => controls.withdraw_stay(),
            500 => controls.request_theme(song.theme(number / 1000 % 2).unwrap()),
            _ => {}
        }
        if number == 40_000 {
            controls.request_finish();
        }
        offline.render(&mut block);
        let theme = controls.current_theme();
        places += usize::from(theme != last);
        last = theme;
    }
    assert_eq!(allocation_count() - before, 0);
    assert!(places > 4, "the song hardly moved: {places}");

    // Resampled playback at non-48 kHz host rates (44.1 kHz, 96 kHz, 384 kHz) must ALSO allocate zero bytes!
    for host_rate in [44_100u32, 96_000, 384_000] {
        let controls_rs = Arc::new(MinstrelControls::default());
        let process_rs = song.start(Ending::StartOver, Arc::clone(&controls_rs));
        let mut offline_rs = Offline::new(host_rate, 2, 128, Box::new(process_rs));
        offline_rs.render(&mut block); // prime first callback

        let before_rs = allocation_count();
        let mut energy = 0.0f64;
        for step in 0..2_000 {
            if step == 500 {
                controls_rs.request_stay();
            } else if step == 1_000 {
                controls_rs.withdraw_stay();
            }
            offline_rs.render(&mut block);
            for &s in &block {
                energy += f64::from(s) * f64::from(s);
            }
        }
        assert_eq!(
            allocation_count() - before_rs,
            0,
            "resampled callback allocated at {host_rate} Hz"
        );
        assert!(
            energy > 1.0,
            "expected audible resampled song at {host_rate} Hz"
        );
    }

    // A song that is still arriving: waiting, playing and being asked. Only the loader, which has its own thread, allocates.
    let bytes: &[u8] = include_bytes!("two-scenes.sasplay");
    let (song, mut loader) = open_arriving_song(bytes, &PHONE).unwrap();
    let controls = Arc::new(MinstrelControls::default());
    let process = song.start(Ending::StartOver, Arc::clone(&controls));
    let mut offline = Offline::new(RATE, 2, 128, Box::new(process));
    offline.render(&mut block);
    let mut allocated = 0;
    for number in 0..20_000 {
        if number % 40 == 0 {
            loader.step().unwrap();
        }
        if number % 1000 == 500 {
            controls.request_theme(song.theme(number / 1000 % 2).unwrap());
        }
        let before = allocation_count();
        offline.render(&mut block);
        allocated += allocation_count() - before;
    }
    assert!(song.waited() > 0 && song.waited() < 20_000 * 128);
    assert_eq!(allocated, 0);

    // A scene that plays again as a whole, since the one that was asked for does not come.
    let bytes = one_scene::song(&one_scene::ramp(60_000), None, true);
    let (song, mut loader) = open_arriving_song(&bytes[..], &PHONE).unwrap();
    while song.loaded().0 < 60_000 {
        loader.step().unwrap();
    }
    let controls = Arc::new(MinstrelControls::default());
    controls.request_theme(song.theme(1).unwrap());
    let process = song.start(Ending::StartOver, Arc::clone(&controls));
    let mut offline = Offline::new(RATE, 2, 128, Box::new(process));
    offline.render(&mut block);
    let before = allocation_count();
    (0..2_000).for_each(|_| offline.render(&mut block));
    assert_eq!(allocation_count() - before, 0);
    assert!(song.repeated() > 2, "{}", song.repeated());

    // One scene alone: how it meets itself becomes known while it plays, or stands still, or has to jump.
    for sound in [one_scene::ramp(60_000), one_scene::noise(60_000)] {
        let bytes = one_scene::song(&sound, None, true);
        for (to, every) in [(0, 20), (0, 100), (1_000_000, 20)] {
            let (song, mut loader) = open_arriving_song(&bytes[..], &PHONE).unwrap();
            let controls = Arc::new(MinstrelControls::default());
            let mut process = song.start(Ending::StartOver, Arc::clone(&controls));
            process.seek_frame(to);
            let mut offline = Offline::new(RATE, 2, 128, Box::new(process));
            offline.render(&mut block);
            let mut allocated = 0;
            for number in 0..4_000 {
                if number % every == 0 {
                    loader.step().unwrap();
                }
                match number % 1000 {
                    300 => controls.request_stay(),
                    500 => controls.request_theme(song.theme(number / 1000 % 2).unwrap()),
                    _ => {}
                }
                let before = allocation_count();
                offline.render(&mut block);
                allocated += allocation_count() - before;
            }
            assert_eq!(allocated, 0, "{to} {every}");
            assert!(song.waited() < 2_000 * 128, "{to} {every}");
        }
    }
}
