//! Dedicated single-test binary proving that `minstrel-ffi`'s realtime audio callbacks
//! (`minstrel_render_interleaved`, `minstrel_render_stem_buses`, varispeed, ducking, pause ramp)
//! perform zero heap allocations or deallocations.

use minstrel_ffi::*;
use runecraft_rt::alloc_guard::{GuardedAlloc, allocation_count};
use scriptorium_codec::{SampleFormat, encode_wav, qoa};

#[global_allocator]
static GUARD: GuardedAlloc = GuardedAlloc;

#[test]
fn ffi_realtime_callbacks_allocate_nothing() {
    let counted = allocation_count();
    drop(std::hint::black_box(Box::new(1u64)));
    assert!(
        allocation_count() > counted,
        "allocator guard must count heap traffic"
    );

    let rate = 48_000u32;
    let tone: Vec<f32> = (0..4_800)
        .map(|i| 0.35 * (i as f32 * 220.0 / rate as f32 * core::f32::consts::TAU).sin())
        .collect();
    let wav = encode_wav(&[&tone, &tone], rate, SampleFormat::F32).unwrap();
    let qoa_bytes = qoa::encode_qoa(&[&tone, &tone], rate).unwrap();

    unsafe {
        let p_interleaved = minstrel_create(44_100, 256);
        let p_stems = minstrel_create(rate, 256);
        assert_eq!(
            minstrel_load_clip_bytes(p_interleaved, wav.as_ptr(), wav.len(), true),
            MINSTREL_OK
        );

        let ptrs = [wav.as_ptr(), qoa_bytes.as_ptr()];
        let lens = [wav.len(), qoa_bytes.len()];
        assert_eq!(
            minstrel_load_stems_bytes(p_stems, ptrs.as_ptr(), lens.as_ptr(), 2, true),
            MINSTREL_OK
        );

        let mut interleaved = [0.0f32; 256 * 2];
        let mut bus0 = [0.0f32; 256 * 2];
        let mut bus1 = [0.0f32; 256 * 2];
        let bus_ptrs = [bus0.as_mut_ptr(), bus1.as_mut_ptr()];

        // Warm one block on each player.
        assert_eq!(
            minstrel_render_interleaved(p_interleaved, interleaved.as_mut_ptr(), 256, 2),
            MINSTREL_OK
        );
        assert_eq!(
            minstrel_render_stem_buses(p_stems, bus_ptrs.as_ptr(), 2, 256),
            MINSTREL_OK
        );

        let before = allocation_count();
        for i in 0..64 {
            let speed = if i % 2 == 0 { 1.15 } else { 0.85 };
            assert_eq!(
                minstrel_set_playback_rate(p_interleaved, speed),
                MINSTREL_OK
            );
            assert_eq!(minstrel_set_dialogue_duck_db(p_stems, -18.0), MINSTREL_OK);
            if i == 32 {
                assert_eq!(minstrel_set_paused(p_interleaved, true), MINSTREL_OK);
            }
            if i == 40 {
                assert_eq!(minstrel_set_paused(p_interleaved, false), MINSTREL_OK);
            }
            assert_eq!(
                minstrel_render_interleaved(p_interleaved, interleaved.as_mut_ptr(), 256, 2),
                MINSTREL_OK
            );
            assert_eq!(
                minstrel_render_stem_buses(p_stems, bus_ptrs.as_ptr(), 2, 256),
                MINSTREL_OK
            );
        }
        let after = allocation_count();
        assert_eq!(
            before,
            after,
            "FFI realtime render allocated {} times",
            after - before
        );

        minstrel_destroy(p_interleaved);
        minstrel_destroy(p_stems);
    }
}
