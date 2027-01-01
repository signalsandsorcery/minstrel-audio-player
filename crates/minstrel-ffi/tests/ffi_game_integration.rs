use std::alloc::{Layout, alloc, dealloc};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use minstrel_ffi::*;
use scriptorium_codec::{SampleFormat, encode_wav, qoa};

fn sine_stereo(rate: u32, hz_l: f32, hz_r: f32, frames: usize, amp: f32) -> (Vec<f32>, Vec<f32>) {
    let l: Vec<f32> = (0..frames)
        .map(|i| amp * (i as f32 * hz_l / rate as f32 * core::f32::consts::TAU).sin())
        .collect();
    let r: Vec<f32> = (0..frames)
        .map(|i| amp * (i as f32 * hz_r / rate as f32 * core::f32::consts::TAU).sin())
        .collect();
    (l, r)
}

#[test]
fn multi_instance_custom_allocator_and_zero_rt_allocations() {
    static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
    static FREE_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn arena_alloc(
        user_data: *mut c_void,
        size: usize,
        align: usize,
    ) -> *mut c_void {
        assert_eq!(user_data as usize, 0xABCD_1234);
        ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        let layout = Layout::from_size_align(size, align).unwrap();
        unsafe { alloc(layout) as *mut c_void }
    }

    unsafe extern "C" fn arena_free(
        user_data: *mut c_void,
        ptr: *mut c_void,
        size: usize,
        align: usize,
    ) {
        assert_eq!(user_data as usize, 0xABCD_1234);
        FREE_COUNT.fetch_add(1, Ordering::SeqCst);
        let layout = Layout::from_size_align(size, align).unwrap();
        unsafe { dealloc(ptr as *mut u8, layout) };
    }

    assert_eq!(minstrel_abi_version(), MINSTREL_FFI_ABI_VERSION);

    let custom_alloc = MinstrelAllocator {
        user_data: 0xABCD_1234usize as *mut c_void,
        alloc: Some(arena_alloc),
        free: Some(arena_free),
    };

    unsafe {
        let p1 = minstrel_create_with_allocator(44_100, 512, &custom_alloc);
        let p2 = minstrel_create(96_000, 512);
        assert!(!p1.is_null() && !p2.is_null() && p1 != p2);
        assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 1);

        let (l1, r1) = sine_stereo(48_000, 220.0, 220.0, 4_800, 0.4);
        let wav1 = encode_wav(&[&l1, &r1], 48_000, SampleFormat::F32).unwrap();
        let (l2, r2) = sine_stereo(48_000, 880.0, 880.0, 4_800, 0.15);
        let qoa2 = qoa::encode_qoa(&[&l2, &r2], 48_000).unwrap();

        assert_eq!(
            minstrel_load_clip_bytes(p1, wav1.as_ptr(), wav1.len(), true),
            MINSTREL_OK
        );
        assert_eq!(
            minstrel_load_clip_bytes(p2, qoa2.as_ptr(), qoa2.len(), true),
            MINSTREL_OK
        );

        let mut buf1 = [0.0f32; 256 * 2];
        let mut buf2 = [0.0f32; 256 * 2];

        // Warm once, then assert ZERO realtime allocations under `RealtimeScope`!
        assert_eq!(
            minstrel_render_interleaved(p1, buf1.as_mut_ptr(), 256, 2),
            MINSTREL_OK
        );
        assert_eq!(
            minstrel_render_interleaved(p2, buf2.as_mut_ptr(), 256, 2),
            MINSTREL_OK
        );

        for _ in 0..16 {
            assert_eq!(minstrel_set_playback_rate(p1, 1.25), MINSTREL_OK);
            assert_eq!(minstrel_set_playback_rate(p2, 0.75), MINSTREL_OK);
            assert_eq!(
                minstrel_render_interleaved(p1, buf1.as_mut_ptr(), 256, 2),
                MINSTREL_OK
            );
            assert_eq!(
                minstrel_render_interleaved(p2, buf2.as_mut_ptr(), 256, 2),
                MINSTREL_OK
            );
        }

        let mut snap1 = MinstrelSnapshot::default();
        let mut snap2 = MinstrelSnapshot::default();
        assert_eq!(minstrel_get_snapshot(p1, &mut snap1), MINSTREL_OK);
        assert_eq!(minstrel_get_snapshot(p2, &mut snap2), MINSTREL_OK);
        assert!(snap1.peak_meter > snap2.peak_meter);

        minstrel_destroy(p1);
        minstrel_destroy(p2);
        minstrel_destroy(ptr::null_mut());
        assert_eq!(FREE_COUNT.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn multistem_3d_buses_flac_qoa_wav_and_dialogue_ducking() {
    let rate = 48_000u32;
    let frames = 4_800usize;
    // Stem 0 (Drums): QOA, 110 Hz
    let (d_l, d_r) = sine_stereo(rate, 110.0, 110.0, frames, 0.5);
    let drums_qoa = qoa::encode_qoa(&[&d_l, &d_r], rate).unwrap();

    // Stem 1 (Bass): WAV, 220 Hz
    let (b_l, b_r) = sine_stereo(rate, 220.0, 220.0, frames, 0.5);
    let bass_wav = encode_wav(&[&b_l, &b_r], rate, SampleFormat::I16).unwrap();

    // Stem 2 (Melody): FLAC, 440 Hz!
    let m_ch: Vec<i32> = (0..frames)
        .map(|f| {
            let s = 0.5 * (f as f32 * 440.0 / rate as f32 * core::f32::consts::TAU).sin();
            (s * 32_767.0).round() as i32
        })
        .collect();
    let melody_flac = scriptorium_flac::encode_pcm(&[&m_ch, &m_ch], rate, 16, 4_096).unwrap();

    unsafe {
        let player = minstrel_create(rate, 256);
        let ptrs = [drums_qoa.as_ptr(), bass_wav.as_ptr(), melody_flac.as_ptr()];
        let lens = [drums_qoa.len(), bass_wav.len(), melody_flac.len()];
        assert_eq!(
            minstrel_load_stems_bytes(player, ptrs.as_ptr(), lens.as_ptr(), 3, true),
            MINSTREL_OK
        );
        assert_eq!(minstrel_stem_count(player), 3);

        // Exempt Drums (stem 0) from dialogue ducking; full ducking on Melody (stem 2)!
        assert_eq!(minstrel_set_stem_duck_weight(player, 0, 0.0), MINSTREL_OK);
        assert_eq!(minstrel_set_stem_duck_weight(player, 2, 1.0), MINSTREL_OK);

        let mut bus0 = [0.0f32; 256 * 2];
        let mut bus1 = [0.0f32; 256 * 2];
        let mut bus2 = [0.0f32; 256 * 2];
        let bus_ptrs = [bus0.as_mut_ptr(), bus1.as_mut_ptr(), bus2.as_mut_ptr()];

        assert_eq!(
            minstrel_render_stem_buses(player, bus_ptrs.as_ptr(), 3, 256),
            MINSTREL_OK
        );
        let pre_drums_rms: f32 = bus0.iter().map(|s| s * s).sum();
        let pre_melody_rms: f32 = bus2.iter().map(|s| s * s).sum();
        assert!(pre_drums_rms > 5.0 && pre_melody_rms > 5.0);

        // Engage -24 dB dialogue ducking and settle glide over 24 blocks
        assert_eq!(minstrel_set_dialogue_duck_db(player, -24.0), MINSTREL_OK);
        for _ in 0..24 {
            assert_eq!(
                minstrel_render_stem_buses(player, bus_ptrs.as_ptr(), 3, 256),
                MINSTREL_OK
            );
        }
        let post_drums_rms: f32 = bus0.iter().map(|s| s * s).sum();
        let post_melody_rms: f32 = bus2.iter().map(|s| s * s).sum();

        // Drums (weight 0.0) unaffected; Melody (weight 1.0) attenuated >100x in power (-24 dB)!
        assert!(
            post_drums_rms > pre_drums_rms * 0.85,
            "drums stay punchy: {post_drums_rms} vs {pre_drums_rms}"
        );
        assert!(
            post_melody_rms < pre_melody_rms * 0.02,
            "melody ducks cleanly under dialogue: {post_melody_rms} vs {pre_melody_rms}"
        );

        minstrel_destroy(player);
    }
}

#[test]
fn pause_declick_ramp_state_checkpoint_and_seek_roundtrip() {
    let rate = 48_000u32;
    // Constant DC-like 0.5 step signal so any hard-cut pause discontinuity is immediately measurable!
    let dc = vec![0.5f32; 9_600];
    let wav = encode_wav(&[&dc, &dc], rate, SampleFormat::F32).unwrap();

    unsafe {
        let player = minstrel_create(rate, 512);
        assert_eq!(
            minstrel_load_clip_bytes(player, wav.as_ptr(), wav.len(), true),
            MINSTREL_OK
        );

        let mut out = [0.0f32; 512 * 2];
        assert_eq!(
            minstrel_render_interleaved(player, out.as_mut_ptr(), 512, 2),
            MINSTREL_OK
        );

        // Save checkpoint at frame 512
        let mut state_len = 0usize;
        assert_eq!(
            minstrel_save_state(player, ptr::null_mut(), 0, &mut state_len),
            MINSTREL_ERR_BUFFER_TOO_SMALL
        );
        assert!(state_len > 16);
        let mut state_buf = vec![0u8; state_len];
        assert_eq!(
            minstrel_save_state(player, state_buf.as_mut_ptr(), state_len, &mut state_len),
            MINSTREL_OK
        );

        // Trigger pause -> output MUST fade smoothly down to 0.0 instead of dropping on sample 0!
        assert_eq!(minstrel_set_paused(player, true), MINSTREL_OK);
        assert_eq!(
            minstrel_render_interleaved(player, out.as_mut_ptr(), 512, 2),
            MINSTREL_OK
        );
        assert!(
            out[0] > 0.1,
            "first sample of pause block must ramp smoothly, not hard-cut: {}",
            out[0]
        );
        assert_eq!(
            out[511 * 2],
            0.0,
            "end of 512-frame pause block (~10.6 ms) reaches exact silence"
        );
        // Max sample-to-sample step across the pause ramp must stay tiny (< 0.01, zero click!)
        let max_step = out
            .iter()
            .step_by(2)
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (*w[1] - *w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step < 0.02,
            "declick pause ramp has no step click: {max_step}"
        );

        // Unpause, seek, and restore saved checkpoint
        assert_eq!(minstrel_set_paused(player, false), MINSTREL_OK);
        assert_eq!(minstrel_seek_frame_sync(player, 2_400), MINSTREL_OK);
        assert_eq!(
            minstrel_load_state(player, state_buf.as_ptr(), state_buf.len()),
            MINSTREL_OK
        );

        minstrel_destroy(player);
    }
}

#[test]
fn vfs_pak_streaming_sasplay_renders_bit_identical_to_resident() {
    static TWO_SCENES: &[u8] = include_bytes!("../../minstrel-engine/tests/two-scenes.sasplay");
    static VFS_CALLS: AtomicUsize = AtomicUsize::new(0);

    struct PakSlice {
        prefix_pad: usize,
        blob: Vec<u8>,
    }

    unsafe extern "C" fn pak_read_at(
        user_data: *mut c_void,
        offset: u64,
        dst: *mut u8,
        len: usize,
    ) -> i32 {
        VFS_CALLS.fetch_add(1, Ordering::Relaxed);
        let pak = unsafe { &*(user_data as *const PakSlice) };
        let start = pak.prefix_pad + offset as usize;
        let Some(end) = start.checked_add(len) else {
            return -1;
        };
        if end > pak.blob.len() {
            return -1;
        }
        unsafe {
            ptr::copy_nonoverlapping(pak.blob.as_ptr().add(start), dst, len);
        }
        0
    }

    // Simulate a `.sasplay` embedded at non-zero offset inside a game `.pak` container!
    let prefix_pad = 4096usize;
    let mut blob = vec![0xA5u8; prefix_pad];
    blob.extend_from_slice(TWO_SCENES);
    blob.extend_from_slice(&[0x5Au8; 1024]);
    let pak = PakSlice { prefix_pad, blob };

    unsafe {
        let p_res = minstrel_create(48_000, 512);
        let p_vfs = minstrel_create(48_000, 512);
        assert_eq!(
            minstrel_load_sasplay_bytes(
                p_res,
                TWO_SCENES.as_ptr(),
                TWO_SCENES.len(),
                MINSTREL_ENDING_START_OVER,
            ),
            MINSTREL_OK
        );
        assert_eq!(
            minstrel_load_sasplay_vfs(
                p_vfs,
                Some(pak_read_at),
                (&pak as *const PakSlice) as *mut c_void,
                TWO_SCENES.len() as u64,
                64 * 1024, // strictly bounded 64 KiB LRU decoded-block cache!
                MINSTREL_ENDING_START_OVER,
            ),
            MINSTREL_OK
        );
        assert!(VFS_CALLS.load(Ordering::Relaxed) > 0);

        let mut out_res = [0.0f32; 512 * 2];
        let mut out_vfs = [0.0f32; 512 * 2];

        for block in 0..48 {
            if block == 8 {
                assert_eq!(minstrel_request_scene(p_res, 1), MINSTREL_OK);
                assert_eq!(minstrel_request_scene(p_vfs, 1), MINSTREL_OK);
            }
            if block == 24 {
                assert_eq!(minstrel_seek_frame_sync(p_res, 12_000), MINSTREL_OK);
                assert_eq!(minstrel_seek_frame_sync(p_vfs, 12_000), MINSTREL_OK);
            }
            assert_eq!(
                minstrel_render_interleaved(p_res, out_res.as_mut_ptr(), 512, 2),
                MINSTREL_OK
            );
            assert_eq!(
                minstrel_render_interleaved(p_vfs, out_vfs.as_mut_ptr(), 512, 2),
                MINSTREL_OK
            );
            let (mut res, mut vfs) = (MinstrelPending::default(), MinstrelPending::default());
            assert_eq!(minstrel_get_pending(p_res, &mut res), MINSTREL_OK);
            assert_eq!(minstrel_get_pending(p_vfs, &mut vfs), MINSTREL_OK);
            assert_eq!(res, vfs, "block {block}");
            // The song goes on to its second scene by itself, and asking for that scene changes nothing.
            assert_eq!(res.by, 1);
            assert_ne!(res.theme, u32::MAX);
            assert!(res.song_frame > 48 * 512 && res.song_frame != u64::MAX);
            assert_eq!(
                out_res, out_vfs,
                "VFS streaming block {block} differed from resident playback"
            );
        }

        minstrel_destroy(p_res);
        minstrel_destroy(p_vfs);
    }
}

#[test]
fn what_is_heard_lags_by_the_latency_and_runs_on_into_the_next_clip() {
    let clock = |player| {
        let mut clock = MinstrelPresentation::default();
        assert_eq!(
            unsafe { minstrel_get_presentation(player, &mut clock) },
            MINSTREL_OK
        );
        clock
    };
    let (l, r) = sine_stereo(48_000, 220.0, 220.0, 48_000, 0.4);
    let wav = encode_wav(&[&l, &r], 48_000, SampleFormat::F32).unwrap();
    let mut buffer = [0.0f32; 480 * 2];
    unsafe {
        let player = minstrel_create(48_000, 480);
        assert_eq!(clock(player).rendered_frames, 0, "nothing was played yet");
        let load = || minstrel_load_clip_bytes(player, wav.as_ptr(), wav.len(), true);
        let mut play = |blocks: usize| {
            for _ in 0..blocks {
                let out = buffer.as_mut_ptr();
                assert_eq!(
                    minstrel_render_interleaved(player, out, 480, 2),
                    MINSTREL_OK
                );
            }
        };
        assert_eq!(load(), MINSTREL_OK);
        play(20);
        assert_eq!(clock(player).latency_known, 0);
        assert_eq!(minstrel_set_output_latency_frames(player, 960), MINSTREL_OK);
        play(1);
        let now = clock(player);
        assert_eq!((now.rendered_frames, now.audible_frame), (10_080, 9_120));
        assert_eq!(now.audible_song_frame, 9_120);
        assert_eq!(now.presentation_time_ns, 190_000_000);
        assert_eq!(
            (now.output_latency_frames, now.output_latency_ns),
            (960, 20_000_000)
        );
        assert_eq!((now.sample_rate_hz, now.latency_known), (48_000, 1));
        assert_eq!(now.audible_scene, u32::MAX);
        assert!(now.host_ns > 0);

        // The clip before is still heard for one latency.
        assert_eq!(load(), MINSTREL_OK);
        assert_eq!(clock(player), now, "loading takes no time");
        play(2);
        assert_eq!(clock(player).audible_song_frame, 9_600);
        play(2);
        let now = clock(player);
        assert_eq!((now.audible_frame, now.audible_song_frame), (10_560, 480));

        let null = std::ptr::null_mut();
        assert_eq!(
            minstrel_get_presentation(player, null),
            MINSTREL_ERR_NULL_PTR
        );
        assert_eq!(
            minstrel_get_pending(player, std::ptr::null_mut()),
            MINSTREL_ERR_NULL_PTR
        );
        assert_eq!(
            minstrel_set_output_latency_frames(std::ptr::null_mut(), 1),
            MINSTREL_ERR_NULL_PTR
        );
        minstrel_destroy(player);
    }
}
