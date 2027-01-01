//! Runepact 1.0 songs of one scene, made here.

use std::collections::BTreeMap;

use runepact_container::{sha256_hex, write_sasplay_archive};
use serde_json::{Value, json};

/// Its jump from the last frame to the first is larger than any step inside: it fades into itself.
pub fn ramp(frames: usize) -> Vec<i32> {
    let step = frames.div_ceil(2_000) as i32;
    (0..frames as i32)
        .flat_map(|at| [at * 9 / step - 9_000, 9_000 - at * 8 / step])
        .collect()
}

/// Noise, whose loop is clean.
pub fn noise(frames: usize) -> Vec<i32> {
    let mut state = 7u32;
    let samples = (0..frames * 2).map(|_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 18) as i32 - 8_192
    });
    samples.collect()
}

/// A song whose arrangement is `sound` alone. `passage` is the one that may repeat, in ticks of 25 frames. With `beside`, a
/// listener can also ask for a scene that the arrangement leaves out.
pub fn song(sound: &[i32], passage: Option<[u32; 2]>, beside: bool) -> Vec<u8> {
    let mut members = BTreeMap::new();
    let mut node = |id: &str, sound: &[i32]| -> Value {
        let bytes = scriptorium_flac::encode_stereo(sound, 48_000, 16, 4096).unwrap();
        let uri = format!("audio/{id}.flac");
        let asset = json!({
            "assetId": id, "uri": uri, "codec": "flac", "firstSample": 0, "trimStartFrames": 0,
            "frameCount": sound.len() / 2, "sha256": sha256_hex(&bytes), "chunkSha256": [],
        });
        members.insert(uri, bytes);
        json!({
            "id": id, "title": id, "milliBpm": 120_000, "meter": {"numerator": 4, "denominator": 4},
            "lengthTicks": sound.len() / 50,
            "realizations": [
                {"kind": "baked-audio", "busLayout": "stereo-master", "sampleRateHz": 48_000, "assets": [asset]},
            ],
        })
    };
    let mut nodes = vec![node("a", sound)];
    if let Some([start, end]) = passage {
        nodes[0]["safeLoopSpan"] = json!({"startTick": start, "endTick": end});
    }
    let mut edges = Vec::new();
    if beside {
        nodes.push(node("b", &ramp(30_000)));
        for (from, to) in [("a", "b"), ("b", "a")] {
            edges.push(json!({
                "id": format!("{from}-{to}"), "from": from, "to": to, "quantization": {"kind": "bar"},
                "overlapTicks": 0, "realizations": [
                    {"kind": "parametric-join", "curve": "equal-power", "overlapTicks": 0},
                ],
            }));
        }
    }
    let work = json!({
        "protocolVersion": "1.0.0", "workId": "alone", "title": "Alone", "ticksPerQuarter": 960,
        "entryNode": "a", "nodes": nodes, "edges": edges, "defaultRoute": ["a"],
    });
    write_sasplay_archive(&serde_json::from_value(work).unwrap(), &members).unwrap()
}
