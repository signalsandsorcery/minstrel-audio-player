#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;

use aethergate::Offline;
use minstrel_engine::charm_host::{CharmMode, CharmRuntime};
use minstrel_engine::song::Ending;
use minstrel_native::{OpenError, RATE, SongOwner};
use serde_json::json;
use sha2::{Digest, Sha256};

fn execute() -> Result<(), OpenError> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let arg1 = args.next();
    let arg2 = args.next();
    match (
        command.as_deref(),
        arg1.as_deref(),
        arg2.as_deref(),
        args.next(),
    ) {
        (Some(command), None, None, None) if command == "--capabilities" => {
            println!(
                "{}",
                json!({"offline": true, "offline_charm": true, "live_output": "unsupported"})
            );
            Ok(())
        }
        (Some(command), Some(path), None, None) if command == "--play" && !path.is_empty() => {
            Err(OpenError::UnsupportedLive)
        }
        (Some(command), Some(path), None, None) if command == "--offline" && !path.is_empty() => {
            render(Path::new(path), None, None)
        }
        (Some(command), Some(mode), Some(path), None)
            if command == "--offline-charm" && !path.is_empty() =>
        {
            let parsed = mode
                .to_str()
                .and_then(CharmMode::parse_name)
                .ok_or(OpenError::Usage)?;
            render(Path::new(path), Some(parsed), None)
        }
        (Some(command), Some(path), Some(wav), None)
            if command == "--offline-wav" && !path.is_empty() && !wav.is_empty() =>
        {
            render(Path::new(path), None, Some(Path::new(wav)))
        }
        _ => Err(OpenError::Usage),
    }
}

/// Plays the whole song with no device, from its entrance to the end of its final silence, and says what was heard.
/// With `wav`, what is heard is also written there as a 16-bit WAV file; a file that is there already is refused.
/// `pcm_sha256` is the hash of the output as interleaved 16-bit little-endian samples, to compare with other players.
fn render(path: &Path, charm_mode: Option<CharmMode>, wav: Option<&Path>) -> Result<(), OpenError> {
    let mut owner = SongOwner::default();
    owner.open_with(path, Ending::Stop)?;
    let song = owner.current.expect("successful open installs a song");
    let mut offline = Offline::new(RATE, 2, 128, Box::new(song.bundle.process));
    let mut allowed = true;
    let mut charm = charm_mode.map(|mode| {
        let mut rt = CharmRuntime::new(RATE, 128);
        rt.set_pact(&song.pact);
        allowed = rt.set_mode(mode);
        rt
    });
    let mut buf = [0.0f32; 256];
    let mut peak = 0.0f32;
    let mut digest = Sha256::new();
    // One second of a song that never ends by itself.
    let frames = song.frames.unwrap_or(u64::from(RATE));
    let mut file = match wav {
        Some(wav) => Some(start_wav(wav, frames)?),
        None => None,
    };
    let mut left = frames;
    while left > 0 {
        let count = left.min(128);
        let block = &mut buf[..count as usize * 2];
        offline.render(block);
        if let Some(rt) = charm.as_mut() {
            rt.process_interleaved_in_place(block);
        }
        for sample in block {
            peak = peak.max(sample.abs());
            let bytes = ((*sample * 32_768.0).round() as i16).to_le_bytes();
            digest.update(bytes);
            if let Some(file) = &mut file {
                file.write_all(&bytes).map_err(OpenError::Io)?;
            }
        }
        left -= count;
    }
    if let Some(file) = &mut file {
        file.flush().map_err(OpenError::Io)?;
    }
    let digest: String = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if let Some(rt) = charm {
        let st = rt.status();
        println!(
            "{}",
            json!({
                "status": "offline_rendered",
                "rate_hz": RATE,
                "frames": frames,
                "channels": 2,
                "peak": peak,
                "pcm_sha256": digest,
                "charm_mode": rt.mode().as_str(),
                "charm_badge": rt.badge().label(),
                "charm_allowed": allowed,
                "quality_tier": format!("{:?}", st.quality_tier),
                "protected_blocks": st.protected_blocks,
                "wet_mix_permille": st.wet_mix_permille,
            })
        );
    } else {
        println!(
            "{}",
            json!({"status":"offline_rendered", "rate_hz": RATE, "frames": frames, "channels": 2, "peak": peak, "pcm_sha256": digest})
        );
    }
    Ok(())
}

/// A new WAV file with the header for `frames` stereo frames of 16 bits.
fn start_wav(path: &Path, frames: u64) -> Result<BufWriter<File>, OpenError> {
    // The header counts bytes in 32 bits: 6 hours.
    let data = frames
        .checked_mul(4)
        .and_then(|bytes| u32::try_from(bytes).ok())
        .filter(|bytes| *bytes <= u32::MAX - 36)
        .ok_or_else(|| OpenError::Io(std::io::Error::other("too long for a WAV file")))?;
    let mut file = BufWriter::new(File::create_new(path).map_err(OpenError::Io)?);
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend((data + 36).to_le_bytes());
    header.extend(b"WAVEfmt ");
    header.extend(16u32.to_le_bytes());
    header.extend(1u16.to_le_bytes()); // whole numbers
    header.extend(2u16.to_le_bytes()); // channels
    header.extend(RATE.to_le_bytes());
    header.extend((RATE * 4).to_le_bytes());
    header.extend(4u16.to_le_bytes());
    header.extend(16u16.to_le_bytes());
    header.extend(b"data");
    header.extend(data.to_le_bytes());
    file.write_all(&header).map_err(OpenError::Io)?;
    Ok(file)
}

fn main() -> ExitCode {
    if let Err(error) = execute() {
        eprintln!(
            "{}",
            json!({"status": error.external_code(), "detail": error.detail()})
        );
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}
