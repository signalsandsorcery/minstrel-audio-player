#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use aethergate::Offline;
use minstrel_native::{OpenError, RATE, SongOwner};
use serde_json::json;

fn execute() -> Result<(), OpenError> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let path = args.next();
    match (command.as_deref(), path.as_deref(), args.next()) {
        (Some(command), None, None) if command == "--capabilities" => {
            println!("{}", json!({"offline": true, "live_output": "unsupported"}));
            Ok(())
        }
        (Some(command), Some(path), None) if command == "--play" && !path.is_empty() => {
            Err(OpenError::UnsupportedLive)
        }
        (Some(command), Some(path), None) if command == "--offline" && !path.is_empty() => {
            render(Path::new(path))
        }
        _ => Err(OpenError::Usage),
    }
}

fn render(path: &Path) -> Result<(), OpenError> {
    let mut owner = SongOwner::default();
    owner.open(path)?;
    let song = owner.current.expect("successful open installs a song");
    let mut offline = Offline::new(RATE, 2, 128, Box::new(song.bundle.process));
    let mut buf = [0.0f32; 256];
    let mut peak = 0.0f32;
    for _ in 0..RATE / 128 {
        offline.render(&mut buf);
        peak = buf
            .iter()
            .fold(peak, |value, sample| value.max(sample.abs()));
    }
    println!(
        "{}",
        json!({"status":"offline_rendered", "rate_hz": RATE, "frames": RATE, "channels": 2, "peak": peak})
    );
    Ok(())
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
