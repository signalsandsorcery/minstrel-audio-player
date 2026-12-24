//! A song's audio callback allocates and frees nothing, whatever a listener asks for. One test only: the count is the
//! whole process's.

use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, RATE, open_song};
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
}
