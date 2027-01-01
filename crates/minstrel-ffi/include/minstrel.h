/*
 * minstrel.h — Clean-room MIT C ABI for Signals & Sorcery Minstrel Interactive Audio Player.
 *
 * Embeds sample-accurate interactive music (.sasplay, WAV, RF64, BW64, AIFF, FLAC, QOA)
 * into Unreal Engine, Unity, Godot, Wwise, FMOD, and custom C/C++/Rust/Zig game engines.
 *
 * Thread safety:
 * - Multiple `MinstrelPlayer*` instances may run concurrently on separate mixer threads
 *   (zero global or thread-local audio singletons).
 * - Control calls (`minstrel_set_*`, `minstrel_request_*`, `minstrel_get_snapshot`) are
 *   wait-free atomics safe to invoke from game-logic or UI threads while the audio thread
 *   calls `minstrel_render_interleaved` or `minstrel_render_stem_buses`.
 * - Loaders (`minstrel_load_*`) and synchronous state calls (`minstrel_save_state`,
 *   `minstrel_load_state`) mutate the engine mode and must be synchronized with or called
 *   outside concurrent render callbacks on the same handle.
 */

#ifndef MINSTREL_FFI_H
#define MINSTREL_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define MINSTREL_FFI_ABI_VERSION 1u
#define MINSTREL_MAX_STEMS 16u

/* Status codes returned by FFI functions (0 = success, negative = error). */
#define MINSTREL_OK 0
#define MINSTREL_ERR_NULL_PTR (-1)
#define MINSTREL_ERR_INVALID_ARG (-2)
#define MINSTREL_ERR_DECODE (-3)
#define MINSTREL_ERR_CONTRACT (-4)
#define MINSTREL_ERR_BUFFER_TOO_SMALL (-5)
#define MINSTREL_ERR_IO (-6)
#define MINSTREL_ERR_PANIC (-100)

/* Arrangement ending policy for `.sasplay` songs. */
#define MINSTREL_ENDING_STOP 0u
#define MINSTREL_ENDING_START_OVER 1u

typedef struct MinstrelPlayer MinstrelPlayer;

/*
 * Optional custom memory allocator callbacks for console/game-engine memory arenas.
 * Pass NULL to `minstrel_create_with_allocator` to use the default Rust allocator.
 */
typedef void* (*MinstrelAllocFn)(void* user_data, size_t size, size_t align);
typedef void  (*MinstrelFreeFn)(void* user_data, void* ptr, size_t size, size_t align);

typedef struct MinstrelAllocator {
    void*           user_data;
    MinstrelAllocFn alloc;
    MinstrelFreeFn  free;
} MinstrelAllocator;

/*
 * Random-access virtual file system (VFS) callback for streaming `.sasplay` archives
 * directly from `.pak` bundles, `StreamingAssets`, or console archives.
 * Must copy exactly `len` bytes starting at `offset` into `dst` and return 0 on success
 * (non-zero on I/O failure or out-of-range read).
 */
typedef int32_t (*MinstrelReadAtFn)(
    void*    user_data,
    uint64_t offset,
    uint8_t* dst,
    size_t   len
);

/* Lock-free atomic state snapshot read via `minstrel_get_snapshot`. */
typedef struct MinstrelSnapshot {
    uint32_t stay_serial;
    uint32_t stay_code;
    uint32_t scene_serial;
    uint32_t scene_code;
    uint32_t current_theme; /* UINT32_MAX if none */
    uint32_t pending_theme; /* UINT32_MAX if none */
    uint8_t  stay_held;
    uint8_t  finished;
    uint8_t  paused;
    uint8_t  reserved;
    float    peak_meter;
    float    rms_meter;
} MinstrelSnapshot;

/* The change that is pending, and when it comes; read via `minstrel_get_pending`. */
typedef struct MinstrelPending {
    uint64_t song_frame; /* where the scene is left, in the unit of audible_song_frame; UINT64_MAX if not known */
    uint32_t theme;      /* UINT32_MAX if none, or for the end of the song */
    uint32_t by;         /* 0 nothing or not known, 1 the song by itself, 2 the listener */
} MinstrelPending;

/* What is heard, one output latency behind what was rendered; read via `minstrel_get_presentation`. */
typedef struct MinstrelPresentation {
    uint64_t rendered_frames;      /* silence while paused included */
    uint64_t audible_frame;        /* never goes back */
    uint64_t audible_song_frame;   /* in the unit of minstrel_request_seek */
    uint64_t presentation_time_ns; /* audible_frame as nanoseconds of audio */
    uint64_t output_latency_ns;
    uint64_t host_ns;              /* when the latest render call began */
    uint32_t output_latency_frames;
    uint32_t sample_rate_hz;       /* 0 before the first render call */
    uint32_t audible_scene;        /* UINT32_MAX if none */
    uint32_t latency_known;        /* 1 once minstrel_set_output_latency_frames was called */
} MinstrelPresentation;

uint32_t minstrel_abi_version(void);

MinstrelPlayer* minstrel_create(uint32_t sample_rate, uint32_t max_block_frames);
MinstrelPlayer* minstrel_create_with_allocator(
    uint32_t                 sample_rate,
    uint32_t                 max_block_frames,
    const MinstrelAllocator* allocator
);
void minstrel_destroy(MinstrelPlayer* player);

int32_t minstrel_set_host_rate(MinstrelPlayer* player, uint32_t sample_rate, uint32_t max_block_frames);

/* Asset loaders */
int32_t minstrel_load_sasplay_bytes(
    MinstrelPlayer* player,
    const uint8_t*  bytes,
    size_t          len,
    uint32_t        ending
);
int32_t minstrel_load_sasplay_vfs(
    MinstrelPlayer*  player,
    MinstrelReadAtFn read_at,
    void*            user_data,
    uint64_t         total_len,
    size_t           cache_budget_bytes,
    uint32_t         ending
);
int32_t minstrel_load_clip_bytes(
    MinstrelPlayer* player,
    const uint8_t*  bytes,
    size_t          len,
    bool            looping
);
int32_t minstrel_load_stems_bytes(
    MinstrelPlayer*       player,
    const uint8_t* const* stem_ptrs,
    const size_t*         stem_lens,
    size_t                stem_count,
    bool                  looping
);

/* Wait-free real-time controls (safe from any game thread while audio renders) */
int32_t minstrel_set_gain_db(MinstrelPlayer* player, float gain_db);
int32_t minstrel_set_paused(MinstrelPlayer* player, bool paused);
int32_t minstrel_set_playback_rate(MinstrelPlayer* player, float rate);
int32_t minstrel_set_dialogue_duck_db(MinstrelPlayer* player, float duck_db);
int32_t minstrel_set_stem_gain(MinstrelPlayer* player, uint32_t stem_index, float gain);
int32_t minstrel_set_stem_muted(MinstrelPlayer* player, uint32_t stem_index, bool muted);
int32_t minstrel_set_stem_duck_weight(MinstrelPlayer* player, uint32_t stem_index, float weight);
int32_t minstrel_set_macro(MinstrelPlayer* player, uint32_t macro_id, float normalized);

int32_t minstrel_request_scene(MinstrelPlayer* player, uint32_t scene_index);
int32_t minstrel_request_stay(MinstrelPlayer* player);
int32_t minstrel_withdraw_stay(MinstrelPlayer* player);
int32_t minstrel_request_finish(MinstrelPlayer* player);
int32_t minstrel_request_seek(MinstrelPlayer* player, uint64_t target_frame);

uint32_t minstrel_stem_count(const MinstrelPlayer* player);
int32_t  minstrel_get_snapshot(const MinstrelPlayer* player, MinstrelSnapshot* out_snapshot);
int32_t  minstrel_get_pending(const MinstrelPlayer* player, MinstrelPending* out_pending);

/* Audio-visual sync: lyrics, lights and video belong with what is heard */
int32_t minstrel_set_output_latency_frames(MinstrelPlayer* player, uint32_t frames);
int32_t minstrel_get_presentation(const MinstrelPlayer* player, MinstrelPresentation* out_presentation);

/* Save-game checkpoints & deterministic synchronous seek */
int32_t minstrel_seek_frame_sync(MinstrelPlayer* player, uint64_t target_frame);
int32_t minstrel_save_state(
    const MinstrelPlayer* player,
    uint8_t*              out_buf,
    size_t                buf_cap,
    size_t*               out_len
);
int32_t minstrel_load_state(
    MinstrelPlayer* player,
    const uint8_t*  buf,
    size_t          len
);

/* Real-time zero-allocation audio callbacks */
int32_t minstrel_render_interleaved(
    MinstrelPlayer* player,
    float*          out_pcm,
    size_t          frames,
    uint32_t        channels
);
int32_t minstrel_render_stem_buses(
    MinstrelPlayer* player,
    float* const*   bus_ptrs,
    size_t          bus_count,
    size_t          frames
);

#ifdef __cplusplus
}
#endif

#endif /* MINSTREL_FFI_H */
