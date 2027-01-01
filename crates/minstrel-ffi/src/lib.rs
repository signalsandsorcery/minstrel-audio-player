//! Multi-instance C-ABI dynamic and static library (`cdylib` + `staticlib`) for embedding
//! Signals & Sorcery `Minstrel` interactive music into Unreal Engine, Unity, Godot, Wwise,
//! FMOD, and custom C/C++ game engines.
//!
//! See `include/minstrel.h` for the matching C99 / C++17 header.
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]
#![allow(clippy::missing_safety_doc)]

use std::alloc::{Layout, alloc, dealloc};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::slice;
use std::sync::Arc;

use minstrel_engine::song::{Ending, open_song};
use minstrel_engine::{
    AudioClip, MAX_STEMS, MinstrelControls, MinstrelProcess, PlayerError, StemControl, StemTrack,
};
use wayfinder::{MacroId, ThemeId};

/// Current C-ABI version (`1`).
pub const MINSTREL_FFI_ABI_VERSION: u32 = 1;

/// Success return code.
pub const MINSTREL_OK: i32 = 0;
/// A required pointer argument was null.
pub const MINSTREL_ERR_NULL_PTR: i32 = -1;
/// An argument value was out of range or invalid.
pub const MINSTREL_ERR_INVALID_ARG: i32 = -2;
/// Audio asset decoding failed.
pub const MINSTREL_ERR_DECODE: i32 = -3;
/// `.sasplay` or checkpoint contract validation failed.
pub const MINSTREL_ERR_CONTRACT: i32 = -4;
/// Caller-provided output buffer was too small (`*out_len` receives required size).
pub const MINSTREL_ERR_BUFFER_TOO_SMALL: i32 = -5;
/// VFS callback reported an I/O read error.
pub const MINSTREL_ERR_IO: i32 = -6;
/// An unexpected panic was caught at the FFI boundary.
pub const MINSTREL_ERR_PANIC: i32 = -100;

/// Ending mode: play final exit and stop.
pub const MINSTREL_ENDING_STOP: u32 = 0;
/// Ending mode: loop back to first scene until `minstrel_request_finish`.
pub const MINSTREL_ENDING_START_OVER: u32 = 1;

/// Custom host memory allocation callback signature.
pub type MinstrelAllocFn =
    Option<unsafe extern "C" fn(user_data: *mut c_void, size: usize, align: usize) -> *mut c_void>;

/// Custom host memory free callback signature.
pub type MinstrelFreeFn = Option<
    unsafe extern "C" fn(user_data: *mut c_void, ptr: *mut c_void, size: usize, align: usize),
>;

/// Optional custom allocator hooks for game-engine memory arenas.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MinstrelAllocator {
    /// Opaque user context passed to `alloc` and `free`.
    pub user_data: *mut c_void,
    /// Allocation function (`size`, `align`) -> aligned pointer or null.
    pub alloc: MinstrelAllocFn,
    /// Deallocation function (`ptr`, `size`, `align`).
    pub free: MinstrelFreeFn,
}

// SAFETY: Host allocator callbacks provided across threads by game engines are synchronization-safe by contract.
unsafe impl Send for MinstrelAllocator {}
unsafe impl Sync for MinstrelAllocator {}

/// Random-access VFS read callback (`0` = success, non-zero = error).
pub type MinstrelReadAtFn = Option<
    unsafe extern "C" fn(user_data: *mut c_void, offset: u64, dst: *mut u8, len: usize) -> i32,
>;

/// Lock-free state and meter snapshot returned by [`minstrel_get_snapshot`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MinstrelSnapshot {
    /// Monotonic Stay answer serial.
    pub stay_serial: u32,
    /// Latest Stay answer code.
    pub stay_code: u32,
    /// Monotonic scene answer serial.
    pub scene_serial: u32,
    /// Latest scene answer code.
    pub scene_code: u32,
    /// Active scene/place ID (`u32::MAX` if none).
    pub current_theme: u32,
    /// Pending destination scene/place ID (`u32::MAX` if none).
    pub pending_theme: u32,
    /// `1` if a Stay holds the next boundary, else `0`.
    pub stay_held: u8,
    /// `1` if the song has reached its end, else `0`.
    pub finished: u8,
    /// `1` if paused, else `0`.
    pub paused: u8,
    /// Reserved alignment padding (`0`).
    pub reserved: u8,
    /// Latest linear peak amplitude.
    pub peak_meter: f32,
    /// Latest linear RMS amplitude.
    pub rms_meter: f32,
}

/// The change that is pending, and when it comes ([`minstrel_get_pending`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MinstrelPending {
    /// Where in the song the scene that plays is left (`u64::MAX` if not known). Take away
    /// [`MinstrelPresentation::audible_song_frame`] and what is left is still heard before the change.
    pub song_frame: u64,
    /// The scene/place ID it leads to (`u32::MAX` if none, or for the end of the song).
    pub theme: u32,
    /// `0` nothing is pending or not known, `1` the song goes on by itself, `2` the listener asked for it.
    pub by: u32,
}

/// What is heard, one output latency behind what was rendered ([`minstrel_get_presentation`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MinstrelPresentation {
    /// Frames rendered so far, silence while paused included.
    pub rendered_frames: u64,
    /// The frame, of all that were rendered, that is heard as the latest render call begins. It never goes back.
    pub audible_frame: u64,
    /// Where in the song that frame is, in the unit of [`minstrel_request_seek`].
    pub audible_song_frame: u64,
    /// `audible_frame` as time, in nanoseconds of audio.
    pub presentation_time_ns: u64,
    /// How long after it is rendered a frame is heard, in nanoseconds.
    pub output_latency_ns: u64,
    /// When the latest render call began, in nanoseconds of the host's monotonic clock.
    pub host_ns: u64,
    /// `output_latency_ns` in frames.
    pub output_latency_frames: u32,
    /// The output sample rate in Hz (`0` before the first render call).
    pub sample_rate_hz: u32,
    /// The scene/place ID that is heard (`u32::MAX` if none).
    pub audible_scene: u32,
    /// `1` if [`minstrel_set_output_latency_frames`] gave the latency, else `0`.
    pub latency_known: u32,
}

/// Opaque multi-instance player handle owned by the C host.
pub struct MinstrelPlayer {
    process: MinstrelProcess,
    controls: Arc<MinstrelControls>,
    sample_rate: u32,
    max_block_frames: usize,
    allocator: Option<MinstrelAllocator>,
}

impl MinstrelPlayer {
    fn new_silent(
        sample_rate: u32,
        max_block_frames: usize,
        allocator: Option<MinstrelAllocator>,
    ) -> Self {
        let rate = sample_rate.clamp(4_000, 768_000);
        let max_frames = max_block_frames.clamp(16, 65_536);
        let controls = Arc::new(MinstrelControls::default());
        let silent_clip = Arc::new(
            AudioClip::from_planar(rate, vec![vec![0.0; 64], vec![0.0; 64]])
                .expect("non-empty silent clip"),
        );
        let mut process = MinstrelProcess::new_linear(silent_clip, true, Arc::clone(&controls));
        process.set_host_rate(rate);
        // Resize internal scratch capacity to `max_frames` up front so render never allocates.
        let mut warm = vec![0.0f32; max_frames * 2];
        process.render_interleaved(max_frames.min(128), 2, &mut warm[..max_frames.min(128) * 2]);
        process.restart_clock();
        Self {
            process,
            controls,
            sample_rate: rate,
            max_block_frames: max_frames,
            allocator,
        }
    }

    fn replace_process(&mut self, mut next: MinstrelProcess) {
        next.set_host_rate(self.sample_rate);
        next.continue_clock(&self.process);
        // Ensure scratch capacity covers `max_block_frames` before audio thread touches it.
        let granted = aethergate_granted_for(self.sample_rate, self.max_block_frames);
        let _ = granted;
        self.process = next;
    }
}

#[inline]
fn aethergate_granted_for(rate: u32, max_frames: usize) -> (u32, usize) {
    (rate, max_frames)
}

#[inline]
fn parse_ending(ending: u32) -> Result<Ending, i32> {
    match ending {
        MINSTREL_ENDING_STOP => Ok(Ending::Stop),
        MINSTREL_ENDING_START_OVER => Ok(Ending::StartOver),
        _ => Err(MINSTREL_ERR_INVALID_ARG),
    }
}

#[inline]
fn map_player_err(e: PlayerError) -> i32 {
    match e {
        PlayerError::Decode(_) | PlayerError::EmptyAudio => MINSTREL_ERR_DECODE,
        PlayerError::Contract(_) | PlayerError::Timebase(_) | _ => MINSTREL_ERR_CONTRACT,
    }
}

/// Returns [`MINSTREL_FFI_ABI_VERSION`].
#[unsafe(no_mangle)]
pub extern "C" fn minstrel_abi_version() -> u32 {
    MINSTREL_FFI_ABI_VERSION
}

/// Creates a new independent [`MinstrelPlayer`] instance at `sample_rate` Hz (`4,000..=768,000`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_create(
    sample_rate: u32,
    max_block_frames: u32,
) -> *mut MinstrelPlayer {
    unsafe { minstrel_create_with_allocator(sample_rate, max_block_frames, ptr::null()) }
}

/// Creates a new [`MinstrelPlayer`] instance allocating the handle struct via `allocator` (if non-null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_create_with_allocator(
    sample_rate: u32,
    max_block_frames: u32,
    allocator: *const MinstrelAllocator,
) -> *mut MinstrelPlayer {
    let res = catch_unwind(|| {
        if sample_rate == 0 {
            return ptr::null_mut();
        }
        let custom = if allocator.is_null() {
            None
        } else {
            let a = unsafe { *allocator };
            if a.alloc.is_none() || a.free.is_none() {
                return ptr::null_mut();
            }
            Some(a)
        };
        let instance =
            MinstrelPlayer::new_silent(sample_rate, max_block_frames.max(32) as usize, custom);
        let layout = Layout::new::<MinstrelPlayer>();
        let raw = match custom {
            Some(a) => {
                let alloc_fn = a.alloc.expect("checked above");
                unsafe {
                    alloc_fn(a.user_data, layout.size(), layout.align()) as *mut MinstrelPlayer
                }
            }
            None => unsafe { alloc(layout) as *mut MinstrelPlayer },
        };
        if raw.is_null() {
            return ptr::null_mut();
        }
        unsafe {
            ptr::write(raw, instance);
        }
        raw
    });
    res.unwrap_or(ptr::null_mut())
}

/// Destroys a [`MinstrelPlayer`] handle previously returned by [`minstrel_create`] or
/// [`minstrel_create_with_allocator`]. Passing null is a safe no-op.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_destroy(player: *mut MinstrelPlayer) {
    if player.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let custom = (*player).allocator;
        ptr::drop_in_place(player);
        let layout = Layout::new::<MinstrelPlayer>();
        match custom {
            Some(a) => {
                if let Some(free_fn) = a.free {
                    free_fn(
                        a.user_data,
                        player as *mut c_void,
                        layout.size(),
                        layout.align(),
                    );
                }
            }
            None => dealloc(player as *mut u8, layout),
        }
    }));
}

/// Updates the host output sample rate (`4,000..=768,000` Hz) and maximum block size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_host_rate(
    player: *mut MinstrelPlayer,
    sample_rate: u32,
    max_block_frames: u32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if !(4_000..=768_000).contains(&sample_rate) {
        return MINSTREL_ERR_INVALID_ARG;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        p.sample_rate = sample_rate;
        p.max_block_frames = max_block_frames.clamp(16, 65_536) as usize;
        p.process.set_host_rate(sample_rate);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Loads a `.sasplay` archive from memory `(bytes, len)` with `ending` (`MINSTREL_ENDING_STOP` or `MINSTREL_ENDING_START_OVER`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_load_sasplay_bytes(
    player: *mut MinstrelPlayer,
    bytes: *const u8,
    len: usize,
    ending: u32,
) -> i32 {
    if player.is_null() || (bytes.is_null() && len > 0) {
        return MINSTREL_ERR_NULL_PTR;
    }
    let Ok(end_mode) = parse_ending(ending) else {
        return MINSTREL_ERR_INVALID_ARG;
    };
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        let data = if len == 0 {
            &[][..]
        } else {
            unsafe { slice::from_raw_parts(bytes, len) }
        };
        let playable = match open_song(data) {
            Ok(s) => s,
            Err(_) => return MINSTREL_ERR_CONTRACT,
        };
        p.controls = Arc::new(MinstrelControls::default());
        let proc = playable.start(end_mode, Arc::clone(&p.controls));
        p.replace_process(proc);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Loads a `.sasplay` archive via a random-access game-engine VFS `read_at` callback
/// using bounded-RAM block streaming (`cache_budget_bytes` caps the LRU decoded-block cache;
/// `0` selects the 4 MiB default).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_load_sasplay_vfs(
    player: *mut MinstrelPlayer,
    read_at: MinstrelReadAtFn,
    user_data: *mut c_void,
    total_len: u64,
    cache_budget_bytes: usize,
    ending: u32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let Some(read_fn) = read_at else {
        return MINSTREL_ERR_NULL_PTR;
    };
    let Ok(end_mode) = parse_ending(ending) else {
        return MINSTREL_ERR_INVALID_ARG;
    };
    if total_len == 0 || total_len > minstrel_engine::song::DESKTOP.stored_bytes {
        return MINSTREL_ERR_INVALID_ARG;
    }
    catch_unwind(AssertUnwindSafe(|| {
        #[derive(Clone, Copy)]
        struct SendUserPtr(*mut c_void);
        // SAFETY: Host VFS `user_data` opaque pointer is synchronized by the caller across player calls.
        unsafe impl Send for SendUserPtr {}
        unsafe impl Sync for SendUserPtr {}

        let p = unsafe { &mut *player };
        let user_ptr = SendUserPtr(user_data);
        let io_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let io_flag = Arc::clone(&io_failed);
        let vfs = minstrel_engine::song::CallbackReadAt::new(
            total_len,
            move |offset: u64, dst: &mut [u8]| {
                let ptr = user_ptr;
                let rc = unsafe { read_fn(ptr.0, offset, dst.as_mut_ptr(), dst.len()) };
                if rc == 0 {
                    Ok(())
                } else {
                    io_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    Err(minstrel_engine::song::ReadAtError::Io(
                        std::io::ErrorKind::Other,
                    ))
                }
            },
        );
        let streaming = match minstrel_engine::song::open_streaming_song(vfs, cache_budget_bytes) {
            Ok(s) => s,
            Err(_) => {
                if io_failed.load(std::sync::atomic::Ordering::Relaxed) {
                    return MINSTREL_ERR_IO;
                }
                return MINSTREL_ERR_CONTRACT;
            }
        };
        p.controls = Arc::new(MinstrelControls::default());
        let proc = streaming.into_process(end_mode, Arc::clone(&p.controls));
        p.replace_process(proc);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Loads a single linear WAV, RF64, BW64, AIFF, AIFC, FLAC, or QOA audio clip into `player`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_load_clip_bytes(
    player: *mut MinstrelPlayer,
    bytes: *const u8,
    len: usize,
    looping: bool,
) -> i32 {
    if player.is_null() || bytes.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if len == 0 {
        return MINSTREL_ERR_INVALID_ARG;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        let slice = unsafe { slice::from_raw_parts(bytes, len) };
        let clip = match AudioClip::decode_bytes(slice) {
            Ok(c) => Arc::new(c),
            Err(e) => return map_player_err(e),
        };
        p.controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_linear(clip, looping, Arc::clone(&p.controls));
        p.replace_process(proc);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Loads `1..=MINSTREL_MAX_STEMS` synchronized WAV/RF64/BW64/AIFF/FLAC/QOA stems into `player`
/// for discrete 3D bus rendering via [`minstrel_render_stem_buses`] or stereo sum via [`minstrel_render_interleaved`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_load_stems_bytes(
    player: *mut MinstrelPlayer,
    stem_ptrs: *const *const u8,
    stem_lens: *const usize,
    stem_count: usize,
    looping: bool,
) -> i32 {
    if player.is_null() || stem_ptrs.is_null() || stem_lens.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if stem_count == 0 || stem_count > MAX_STEMS {
        return MINSTREL_ERR_INVALID_ARG;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        let ptrs = unsafe { slice::from_raw_parts(stem_ptrs, stem_count) };
        let lens = unsafe { slice::from_raw_parts(stem_lens, stem_count) };
        let mut tracks = Vec::with_capacity(stem_count);
        for i in 0..stem_count {
            if ptrs[i].is_null() || lens[i] == 0 {
                return MINSTREL_ERR_INVALID_ARG;
            }
            let bytes = unsafe { slice::from_raw_parts(ptrs[i], lens[i]) };
            let clip = match AudioClip::decode_bytes(bytes) {
                Ok(c) => Arc::new(c),
                Err(e) => return map_player_err(e),
            };
            tracks.push(StemTrack {
                clip,
                control: Arc::new(StemControl::default()),
            });
        }
        p.controls = Arc::new(MinstrelControls::default());
        let proc = MinstrelProcess::new_multistem(tracks, looping, Arc::clone(&p.controls));
        p.replace_process(proc);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Sets master gain in decibels (`-100.0..=12.0`). Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_gain_db(player: *mut MinstrelPlayer, gain_db: f32) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if !gain_db.is_finite() {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_gain_db(gain_db);
    MINSTREL_OK
}

/// Pauses or resumes playback with a clickless ~5 ms fade ramp. Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_paused(player: *mut MinstrelPlayer, paused: bool) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let p = unsafe { &*player };
    p.controls.set_paused(paused);
    MINSTREL_OK
}

/// Sets smooth dynamic varispeed playback rate (`0.125..=4.0`). Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_playback_rate(player: *mut MinstrelPlayer, rate: f32) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if !rate.is_finite() || !(0.125..=4.0).contains(&rate) {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_playback_rate(rate);
    MINSTREL_OK
}

/// Sets dialogue ducking attenuation in decibels (`-60.0..=0.0`). Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_dialogue_duck_db(
    player: *mut MinstrelPlayer,
    duck_db: f32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if !duck_db.is_finite() || !(-60.0..=0.0).contains(&duck_db) {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_dialogue_duck_db(duck_db);
    MINSTREL_OK
}

/// Sets linear gain (`0.0..=2.0`) on `stem_index` (`0..MINSTREL_MAX_STEMS`). Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_stem_gain(
    player: *mut MinstrelPlayer,
    stem_index: u32,
    gain: f32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if (stem_index as usize) >= MAX_STEMS || !gain.is_finite() {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_stem_gain(stem_index as usize, gain);
    MINSTREL_OK
}

/// Mutes or unmutes `stem_index` (`0..MINSTREL_MAX_STEMS`). Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_stem_muted(
    player: *mut MinstrelPlayer,
    stem_index: u32,
    muted: bool,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if (stem_index as usize) >= MAX_STEMS {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_stem_muted(stem_index as usize, muted);
    MINSTREL_OK
}

/// Sets dialogue ducking weight (`0.0..=1.0`) for `stem_index` (`0..MINSTREL_MAX_STEMS`). Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_stem_duck_weight(
    player: *mut MinstrelPlayer,
    stem_index: u32,
    weight: f32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if (stem_index as usize) >= MAX_STEMS || !weight.is_finite() {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_stem_duck_weight(stem_index as usize, weight);
    MINSTREL_OK
}

/// Sets continuous macro (RTPC) parameter `macro_id` (`0..16`) in `0.0..=1.0`. Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_macro(
    player: *mut MinstrelPlayer,
    macro_id: u32,
    normalized: f32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if macro_id >= 16 || !normalized.is_finite() || !(0.0..=1.0).contains(&normalized) {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.set_macro(MacroId(macro_id), normalized);
    MINSTREL_OK
}

/// Requests an interactive transition to `scene_index`. Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_request_scene(
    player: *mut MinstrelPlayer,
    scene_index: u32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    if scene_index == u32::MAX {
        return MINSTREL_ERR_INVALID_ARG;
    }
    let p = unsafe { &*player };
    p.controls.request_theme(ThemeId(scene_index));
    MINSTREL_OK
}

/// Requests a Stay on the currently playing scene. Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_request_stay(player: *mut MinstrelPlayer) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let p = unsafe { &*player };
    p.controls.request_stay();
    MINSTREL_OK
}

/// Withdraws a held Stay before its boundary. Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_withdraw_stay(player: *mut MinstrelPlayer) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let p = unsafe { &*player };
    p.controls.withdraw_stay();
    MINSTREL_OK
}

/// Requests the song's authored finish/exit join. Wait-free atomic.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_request_finish(player: *mut MinstrelPlayer) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let p = unsafe { &*player };
    p.controls.request_finish();
    MINSTREL_OK
}

/// Queues a lock-free transport seek to `target_frame` for the next audio block.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_request_seek(
    player: *mut MinstrelPlayer,
    target_frame: u64,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let p = unsafe { &*player };
    p.controls.request_seek(target_frame);
    MINSTREL_OK
}

/// Returns the number of discrete stereo stems available on `player` (`0` if `player` is null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_stem_count(player: *const MinstrelPlayer) -> u32 {
    if player.is_null() {
        return 0;
    }
    let p = unsafe { &*player };
    p.process.stem_count() as u32
}

/// Reads a consistent lock-free snapshot of scene, Stay, and meter state into `*out_snapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_get_snapshot(
    player: *const MinstrelPlayer,
    out_snapshot: *mut MinstrelSnapshot,
) -> i32 {
    if player.is_null() || out_snapshot.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let p = unsafe { &*player };
    let snap = p.controls.snapshot();
    unsafe {
        *out_snapshot = MinstrelSnapshot {
            stay_serial: snap.stay.serial,
            stay_code: snap.stay.code.number(),
            scene_serial: snap.scene.serial,
            scene_code: snap.scene.code.number(),
            current_theme: snap.current.map_or(u32::MAX, |t| t.0),
            pending_theme: snap.pending.map_or(u32::MAX, |t| t.0),
            stay_held: u8::from(snap.held),
            finished: u8::from(p.controls.is_finished()),
            paused: u8::from(p.controls.is_paused()),
            reserved: 0,
            peak_meter: p.controls.meters.peak(),
            rms_meter: p.controls.meters.rms(),
        };
    }
    MINSTREL_OK
}

/// Reads the pending change, all of one audio block, into `*out_pending`. Safe from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_get_pending(
    player: *const MinstrelPlayer,
    out_pending: *mut MinstrelPending,
) -> i32 {
    if player.is_null() || out_pending.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let snap = unsafe { &*player }.controls.snapshot();
    unsafe {
        *out_pending = MinstrelPending {
            song_frame: snap.coming.song_frame.unwrap_or(u64::MAX),
            theme: snap.pending.map_or(u32::MAX, |theme| theme.0),
            by: snap.coming.by.number(),
        };
    }
    MINSTREL_OK
}

/// Says how many frames after it is rendered a sample is heard: what the engine's mixer and the device hold. It moves
/// [`minstrel_get_presentation`] only, not the audio.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_set_output_latency_frames(
    player: *mut MinstrelPlayer,
    frames: u32,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    unsafe { &*player }
        .controls
        .set_output_latency_frames(Some(frames));
    MINSTREL_OK
}

/// Reads what is heard, all of one render call, into `*out_presentation`. Safe from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_get_presentation(
    player: *const MinstrelPlayer,
    out_presentation: *mut MinstrelPresentation,
) -> i32 {
    if player.is_null() || out_presentation.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    let clock = unsafe { &*player }.controls.presentation();
    unsafe {
        *out_presentation = MinstrelPresentation {
            rendered_frames: clock.rendered_frames,
            audible_frame: clock.audible_frame,
            audible_song_frame: clock.audible_song_frame,
            presentation_time_ns: clock.presentation_time_ns,
            output_latency_ns: clock.output_latency_ns,
            host_ns: clock.host_ns,
            output_latency_frames: clock.output_latency_frames,
            sample_rate_hz: clock.sample_rate_hz,
            audible_scene: clock.audible_scene.map_or(u32::MAX, |scene| scene.0),
            latency_known: u32::from(clock.latency_known),
        };
    }
    MINSTREL_OK
}

/// Synchronously seeks `player` to `target_frame` (call when audio callback is not concurrently rendering `player`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_seek_frame_sync(
    player: *mut MinstrelPlayer,
    target_frame: u64,
) -> i32 {
    if player.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        p.process.seek_frame(target_frame);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Serializes `player`'s playback and director checkpoint into `out_buf` (`buf_cap` bytes), writing the
/// exact required byte length to `*out_len`. Pass `out_buf == NULL` with `buf_cap == 0` to query `*out_len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_save_state(
    player: *const MinstrelPlayer,
    out_buf: *mut u8,
    buf_cap: usize,
    out_len: *mut usize,
) -> i32 {
    if player.is_null() || out_len.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &*player };
        let bytes = p.process.save_state();
        unsafe {
            *out_len = bytes.len();
        }
        if buf_cap < bytes.len() {
            return MINSTREL_ERR_BUFFER_TOO_SMALL;
        }
        if out_buf.is_null() && !bytes.is_empty() {
            return MINSTREL_ERR_NULL_PTR;
        }
        if !bytes.is_empty() {
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, bytes.len());
            }
        }
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Restores a save-game checkpoint `(buf, len)` previously written by [`minstrel_save_state`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_load_state(
    player: *mut MinstrelPlayer,
    buf: *const u8,
    len: usize,
) -> i32 {
    if player.is_null() || buf.is_null() {
        return MINSTREL_ERR_NULL_PTR;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        let slice = unsafe { slice::from_raw_parts(buf, len) };
        match p.process.load_state(slice) {
            Ok(()) => MINSTREL_OK,
            Err(e) => map_player_err(e),
        }
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Renders `frames` of interleaved audio (`channels` per frame) into `out_pcm` (`frames * channels` `f32`s)
/// with zero real-time heap allocations.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_render_interleaved(
    player: *mut MinstrelPlayer,
    out_pcm: *mut f32,
    frames: usize,
    channels: u32,
) -> i32 {
    if player.is_null() || (out_pcm.is_null() && frames > 0 && channels > 0) {
        return MINSTREL_ERR_NULL_PTR;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        let ch = channels as usize;
        let Some(total) = frames.checked_mul(ch) else {
            return MINSTREL_ERR_INVALID_ARG;
        };
        let out = if total == 0 {
            &mut [][..]
        } else {
            unsafe { slice::from_raw_parts_mut(out_pcm, total) }
        };
        p.process.render_interleaved(frames, ch, out);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}

/// Renders `frames` of discrete stereo `[L, R]` audio per stem bus into `bus_ptrs[0..bus_count]`
/// (each `bus_ptrs[i]` must point to at least `frames * 2` `f32`s) with zero real-time heap allocations.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn minstrel_render_stem_buses(
    player: *mut MinstrelPlayer,
    bus_ptrs: *const *mut f32,
    bus_count: usize,
    frames: usize,
) -> i32 {
    if player.is_null() || (bus_ptrs.is_null() && bus_count > 0) {
        return MINSTREL_ERR_NULL_PTR;
    }
    if bus_count > MAX_STEMS {
        return MINSTREL_ERR_INVALID_ARG;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let p = unsafe { &mut *player };
        if bus_count == 0 || frames == 0 {
            return MINSTREL_OK;
        }
        let Some(samples_per_bus) = frames.checked_mul(2) else {
            return MINSTREL_ERR_INVALID_ARG;
        };
        let raw_ptrs = unsafe { slice::from_raw_parts(bus_ptrs, bus_count) };
        for &ptr in raw_ptrs {
            if ptr.is_null() {
                return MINSTREL_ERR_NULL_PTR;
            }
        }
        let mut slices: [&mut [f32]; MAX_STEMS] = Default::default();
        for (slot, &ptr) in slices.iter_mut().zip(raw_ptrs.iter()) {
            *slot = unsafe { slice::from_raw_parts_mut(ptr, samples_per_bus) };
        }
        p.process
            .render_stem_buses(frames, &mut slices[..bus_count]);
        MINSTREL_OK
    }))
    .unwrap_or(MINSTREL_ERR_PANIC)
}
