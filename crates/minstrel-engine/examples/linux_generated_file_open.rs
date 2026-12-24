use std::error::Error;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::{AudioClip, MinstrelControls, MinstrelProcess, PlayerError, SasplayBundle};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;
const A: (&str, usize, i16) = ("A", 128, 3000);
const B: (&str, usize, i16) = ("B", 256, 3600);
const C: (&str, usize, i16) = ("C", 384, 4200);

#[derive(Clone, Copy)]
enum Route {
    LegacyDraft,
    Generated960,
}

impl Route {
    fn section_frames(self) -> usize {
        match self {
            Self::LegacyDraft => 3_429,
            Self::Generated960 => 96_000,
        }
    }
}

struct PreparedSong {
    bundle: SasplayBundle,
    controls: Arc<MinstrelControls>,
}

fn open_song(
    current: &mut Option<PreparedSong>,
    root: &Path,
    route: Route,
) -> Result<(), Box<dyn Error>> {
    let manifest = fs::read_to_string(root.join("manifest.json"))?;
    let controls = Arc::new(MinstrelControls::default());
    let asset = |uri: &str| {
        if !matches!(
            uri,
            "stems/a-pad.wav"
                | "stems/a-pulse.wav"
                | "stems/b-pad.wav"
                | "stems/b-pulse.wav"
                | "stems/c-pad.wav"
                | "stems/c-pulse.wav"
        ) {
            return Err(PlayerError::Decode(format!(
                "unadmitted generated asset: {uri}"
            )));
        }
        let bytes = fs::read(root.join(uri))
            .map_err(|error| PlayerError::Decode(format!("{uri}: {error}")))?;
        Ok(Arc::new(AudioClip::decode_bytes(&bytes)?))
    };
    let bundle = match route {
        Route::LegacyDraft => MinstrelProcess::from_sasplay_manifest(
            &manifest,
            RATE,
            42,
            Arc::clone(&controls),
            asset,
        ),
        Route::Generated960 => MinstrelProcess::from_sasplay_manifest_with_ppq(
            &manifest,
            960,
            RATE,
            42,
            Arc::clone(&controls),
            asset,
        ),
    }?;
    *current = Some(PreparedSong { bundle, controls });
    Ok(())
}

fn render_path(
    root: &Path,
    route: Route,
    targets: [(&str, usize, i16); 3],
) -> Result<(usize, Vec<usize>), Box<dyn Error>> {
    let mut current = None;
    open_song(&mut current, root, route)?;
    let PreparedSong { bundle, controls } = current.expect("successful open installs the song");
    let mut offline = Offline::new(RATE, 2, BLOCK as u32, Box::new(bundle.process));
    assert_eq!(
        (offline.granted().rate, offline.granted().channels),
        (RATE, 2)
    );

    let section_frames = route.section_frames();
    let mut output = vec![0.0; (section_frames * 3 + BLOCK * 8) * 2];
    for (section_index, section) in output.chunks_mut(section_frames * 2).enumerate() {
        let mut blocks = section.chunks_mut(BLOCK * 2);
        offline.render(blocks.next().expect("section begins with one block"));
        if let Some((theme, _, _)) = targets.get(section_index) {
            controls.request_theme(bundle.theme_ids[*theme]);
        }
        for block in blocks {
            offline.render(block);
        }
    }

    let mut markers = Vec::with_capacity(8);
    for (index, (theme, offset, amplitude)) in std::iter::once(A).chain(targets).enumerate() {
        let section = index * section_frames;
        let end = ((index + 1) * section_frames).min(output.len() / 2);
        for (delta, pcm) in [(0, amplitude), (32, amplitude + 200)] {
            let sample = f32::from(pcm) / 32_768.0;
            let mut matches = output[section * 2..end * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, pair)| **pair == [sample; 2]);
            let frame = matches
                .next()
                .ok_or_else(|| format!("no marker for {theme}"))?
                .0
                + section;
            if matches.next().is_some() || frame < section + offset + delta {
                return Err(format!("ambiguous or early marker for {theme}").into());
            }
            let delay = frame - (section + offset + delta);
            if let Some(first) = markers.first()
                && delay != *first - A.1
            {
                return Err(format!("inconsistent measured delay for {theme}").into());
            }
            markers.push(frame);
        }
    }
    Ok((markers[0] - A.1, markers))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let route = match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("legacy-draft") => Route::LegacyDraft,
        Some("generated-960") => Route::Generated960,
        _ => return Err("expected a verified generated route".into()),
    };
    let root = args.next().ok_or("verified member directory missing")?;
    if args.next().is_some() {
        return Err("expected one verified member directory".into());
    }
    let root = Path::new(&root);
    let (delay, abc) = render_path(root, route, [B, C, A])?;
    let (reverse_delay, acb) = render_path(root, route, [C, B, A])?;
    if delay != reverse_delay {
        return Err("independent opens measured different limiter delays".into());
    }
    let section = route.section_frames();
    println!(
        "{{\"rate\":{RATE},\"section_frames\":{section},\"delay_frames\":{delay},\"abca\":{abc:?},\"acba\":{acb:?}}}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_stage_refusal_preserves_prepared_song() {
        let root = std::env::var_os("MINSTREL_VERIFIED_FIXTURE").expect("verified draft fixture");
        let root = Path::new(&root);
        let mut current = None;
        open_song(&mut current, root, Route::LegacyDraft).unwrap();
        let original_controls = Arc::clone(&current.as_ref().unwrap().controls);
        let invalid =
            std::env::var_os("MINSTREL_INVALID_PAYLOAD").expect("invalid musical fixture");
        let invalid = Path::new(&invalid);
        for (path, route) in [
            (root.join("missing"), Route::LegacyDraft),
            (invalid.into(), Route::Generated960),
        ] {
            assert!(open_song(&mut current, &path, route).is_err());
            assert!(Arc::ptr_eq(
                &original_controls,
                &current.as_ref().unwrap().controls
            ));
        }
    }
}
