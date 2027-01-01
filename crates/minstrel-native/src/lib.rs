#![forbid(unsafe_code)]

pub mod android;

#[cfg(feature = "prototype-songs")]
mod prototype;

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use minstrel_engine::song::{self, ArtistPact, Ending, Refusal, fresh_seed, open_song};
use minstrel_engine::{MinstrelControls, PlayerError, SasplayBundle};

#[cfg(feature = "prototype-songs")]
pub use prototype::GENERATED_VERSION;

pub const RATE: u32 = song::RATE;
const MAX_ARCHIVE: u64 = song::default_limits().stored_bytes;

#[derive(Debug)]
pub enum OpenError {
    Io(std::io::Error),
    /// The song's reader refused it.
    Refused(Refusal),
    Archive(&'static str),
    Zip(zip::result::ZipError),
    Manifest(String),
    UnsupportedVersion(String),
    UnsupportedLive,
    Usage,
    Asset(String),
    Stage(PlayerError),
}

impl OpenError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Refused(refusal) => refusal.code.map_or("invalid_package", |code| code.as_str()),
            Self::Archive(_) | Self::Zip(_) => "invalid_archive",
            Self::Manifest(_) => "invalid_manifest",
            Self::UnsupportedVersion(_) => "unsupported_version",
            Self::UnsupportedLive => "unsupported_live",
            Self::Usage => "usage",
            Self::Asset(_) => "invalid_asset",
            Self::Stage(_) => "stage_failed",
        }
    }

    pub fn external_code(&self) -> &'static str {
        match self {
            Self::Refused(_)
            | Self::UnsupportedVersion(_)
            | Self::UnsupportedLive
            | Self::Usage => self.code(),
            _ => "invalid_package",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Io(error) => error.to_string(),
            Self::Refused(refusal) => refusal.message.clone(),
            Self::Zip(error) => error.to_string(),
            Self::Stage(error) => error.to_string(),
            Self::Manifest(detail) | Self::UnsupportedVersion(detail) | Self::Asset(detail) => {
                detail.clone()
            }
            Self::Archive(detail) => (*detail).into(),
            Self::UnsupportedLive => "no qualified native output route".into(),
            Self::Usage => {
                "minstrel --offline FILE | --offline-wav FILE NEW.wav | --offline-charm MODE FILE | --capabilities | --play FILE"
                    .into()
            }
        }
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.detail())
    }
}

impl std::error::Error for OpenError {}

pub struct PreparedSong {
    pub bundle: SasplayBundle,
    pub controls: Arc<MinstrelControls>,
    /// How many frames it plays before it ends by itself. `None`: it goes on until somebody ends it.
    pub frames: Option<u64>,
    /// What the song's artist lets charms do.
    pub pact: ArtistPact,
}

#[derive(Default)]
pub struct SongOwner {
    pub current: Option<PreparedSong>,
}

impl SongOwner {
    /// Opens a song that starts over after its last scene, for a listener.
    pub fn open(&mut self, path: &Path) -> Result<(), OpenError> {
        self.open_with(path, Ending::StartOver)
    }

    /// Opens a song. If it is refused, the one before it stays.
    pub fn open_with(&mut self, path: &Path, ending: Ending) -> Result<(), OpenError> {
        let song = prepare_song(read_file(path)?, ending)?;
        self.current = Some(song);
        Ok(())
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, OpenError> {
    let info = std::fs::symlink_metadata(path).map_err(OpenError::Io)?;
    if !info.is_file() || info.len() > MAX_ARCHIVE {
        return Err(OpenError::Archive("expected a bounded regular ZIP"));
    }
    let file = File::open(path).map_err(OpenError::Io)?;
    let verified = file.metadata().map_err(OpenError::Io)?;
    if !verified.is_file() || verified.len() > MAX_ARCHIVE {
        return Err(OpenError::Archive("expected a bounded regular ZIP"));
    }
    let mut body = Vec::new();
    file.take(MAX_ARCHIVE + 1)
        .read_to_end(&mut body)
        .map_err(OpenError::Io)?;
    if body.len() as u64 > MAX_ARCHIVE {
        return Err(OpenError::Archive("ZIP exceeds input bound"));
    }
    Ok(body)
}

/// `theme_ids` has each scene's id with its first place in the arrangement.
fn prepare_song(body: Vec<u8>, ending: Ending) -> Result<PreparedSong, OpenError> {
    #[cfg(feature = "prototype-songs")]
    if prototype::is_prototype(&body) {
        return prototype::prepare_song(body);
    }
    let song = open_song(&body).map_err(OpenError::Refused)?;
    let scenes = song.song().scenes.iter().enumerate();
    let theme_ids =
        scenes.filter_map(|(at, scene)| Some((scene.id.clone(), song.theme_of_scene(at)?)));
    let controls = Arc::new(MinstrelControls::default());
    let seed = fresh_seed();
    Ok(PreparedSong {
        bundle: SasplayBundle {
            theme_ids: theme_ids.collect(),
            process: song.start_seeded(ending, Arc::clone(&controls), seed),
        },
        controls,
        frames: (ending == Ending::Stop).then(|| song.frames_seeded(seed)),
        pact: song.pact().clone(),
    })
}
