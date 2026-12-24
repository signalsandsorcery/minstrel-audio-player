#![forbid(unsafe_code)]

pub mod android;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

use minstrel_engine::{AudioClip, MinstrelControls, MinstrelProcess, PlayerError, SasplayBundle};
use runepact::{
    CONTRACT_VERSION_V1_DRAFT, ContainerLayout, SasplayManifest, StemCodec, ThemeManifest,
    TransitionKindSpec, TransitionSpec,
};
use serde::Deserialize;
use zip::{CompressionMethod, ZipArchive};

pub const GENERATED_VERSION: &str = "0.2.0-generated-timebase";
pub const RATE: u32 = 48_000;
const PPQ: u32 = 960;
const MAX_ARCHIVE: u64 = 16 * 1024 * 1024;
const MAX_MEMBER: u64 = 4 * 1024 * 1024;
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_ENTRIES: usize = 65;

#[derive(Debug)]
pub enum OpenError {
    Io(std::io::Error),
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
            Self::UnsupportedVersion(_) | Self::UnsupportedLive | Self::Usage => self.code(),
            _ => "invalid_package",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Io(error) => error.to_string(),
            Self::Zip(error) => error.to_string(),
            Self::Stage(error) => error.to_string(),
            Self::Manifest(detail) | Self::UnsupportedVersion(detail) | Self::Asset(detail) => {
                detail.clone()
            }
            Self::Archive(detail) => (*detail).into(),
            Self::UnsupportedLive => "no qualified native output route".into(),
            Self::Usage => "minstrel --offline FILE | --capabilities | --play FILE".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    contract_version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Timebase {
    ticks_per_quarter: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireSong {
    #[serde(rename = "contractVersion")]
    _contract_version: String,
    timebase: Timebase,
    title: Option<String>,
    initial_theme: String,
    container_layout: ContainerLayout,
    #[serde(deserialize_with = "unique_themes")]
    themes: BTreeMap<String, ThemeManifest>,
    transitions: Vec<TransitionSpec>,
}

fn unique_themes<'de, D>(input: D) -> Result<BTreeMap<String, ThemeManifest>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Themes;

    impl<'de> serde::de::Visitor<'de> for Themes {
        type Value = BTreeMap<String, ThemeManifest>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("themes with unique names")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> Result<Self::Value, M::Error> {
            let mut themes = BTreeMap::new();
            while let Some((name, theme)) = input.next_entry()? {
                if themes.insert(name, theme).is_some() {
                    return Err(serde::de::Error::custom("duplicate theme name"));
                }
            }
            Ok(themes)
        }
    }

    input.deserialize_map(Themes)
}

pub struct PreparedSong {
    pub bundle: SasplayBundle,
    pub controls: Arc<MinstrelControls>,
}

#[derive(Default)]
pub struct SongOwner {
    pub current: Option<PreparedSong>,
}

impl SongOwner {
    pub fn open(&mut self, path: &Path) -> Result<(), OpenError> {
        let song = prepare_song(read_file(path)?)?;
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

fn asset_name(name: &str, parent: &str) -> bool {
    let Some((actual_parent, file)) = name.split_once('/') else {
        return false;
    };
    let Some(stem) = file.strip_suffix(".wav") else {
        return false;
    };
    actual_parent == parent
        && !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn read_archive(bytes: Vec<u8>) -> Result<BTreeMap<String, Vec<u8>>, OpenError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(OpenError::Zip)?;
    if archive.is_empty() || archive.len() > MAX_ENTRIES || archive.has_duplicate_names() {
        return Err(OpenError::Archive(
            "invalid ZIP member count or duplicate name",
        ));
    }
    if archive.has_overlapping_entries().map_err(OpenError::Zip)? {
        return Err(OpenError::Archive("overlapping ZIP members"));
    }

    archive
        .validate_header_consistency()
        .map_err(OpenError::Zip)?;
    let mut output = BTreeMap::new();
    let mut total = 0;
    for index in 0..archive.len() {
        let member = archive.by_index(index).map_err(OpenError::Zip)?;
        let name = std::str::from_utf8(member.name_raw())
            .map_err(|_| OpenError::Archive("ZIP member name must be UTF-8"))?
            .to_owned();
        let limit = if name == "manifest.json" {
            MAX_MANIFEST
        } else if asset_name(&name, "stems") || asset_name(&name, "bridges") {
            MAX_MEMBER
        } else {
            return Err(OpenError::Archive("unsupported ZIP member path"));
        };
        let size = member.size();
        total += size.min(MAX_MEMBER + 1);
        if !member.is_file()
            || member.is_symlink()
            || member.encrypted()
            || member.compression() != CompressionMethod::Stored
            || size > limit
            || total > MAX_ARCHIVE
        {
            return Err(OpenError::Archive(
                "unsupported ZIP member type, compression or size",
            ));
        }
        let mut bytes = Vec::new();
        member
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(OpenError::Io)?;
        if bytes.len() as u64 != size {
            return Err(OpenError::Archive(
                "ZIP member size differs from its header",
            ));
        }
        output.insert(name, bytes);
    }
    Ok(output)
}

fn prepare_song(body: Vec<u8>) -> Result<PreparedSong, OpenError> {
    let mut members = read_archive(body)?;
    let manifest = members
        .remove("manifest.json")
        .ok_or(OpenError::Archive("missing manifest.json"))?;
    let identity: Identity = serde_json::from_slice(&manifest)
        .map_err(|error| OpenError::Manifest(error.to_string()))?;
    if identity.contract_version != GENERATED_VERSION {
        return Err(OpenError::UnsupportedVersion(identity.contract_version));
    }

    let wire: WireSong = serde_json::from_slice(&manifest)
        .map_err(|error| OpenError::Manifest(error.to_string()))?;
    if wire.timebase.ticks_per_quarter != PPQ
        || wire.container_layout != ContainerLayout::LooseFiles
    {
        return Err(OpenError::Manifest(
            "expected explicit 960 PPQ loose files".into(),
        ));
    }
    let musical = SasplayManifest {
        contract_version: CONTRACT_VERSION_V1_DRAFT.into(),
        title: wire.title,
        initial_theme: wire.initial_theme,
        container_layout: Some(wire.container_layout),
        themes: wire.themes,
        transitions: wire.transitions,
    };
    musical
        .validate()
        .map_err(|error| OpenError::Manifest(error.to_string()))?;

    if musical.themes.values().any(|theme| {
        u16::try_from(theme.meter.numerator).is_err()
            || u16::try_from(theme.meter.denominator).is_err()
    }) {
        return Err(OpenError::Manifest(
            "meter exceeds the runtime range".into(),
        ));
    }

    let mut roster = BTreeSet::new();
    let mut references = 0;
    for stem in musical.themes.values().flat_map(|theme| &theme.stems) {
        if stem.codec != StemCodec::Wav || !asset_name(&stem.uri, "stems") {
            return Err(OpenError::Asset(stem.uri.clone()));
        }
        references += 1;
        roster.insert(stem.uri.as_str());
    }
    for bridge in musical
        .transitions
        .iter()
        .filter(|edge| edge.kind == TransitionKindSpec::Bridge)
    {
        let uri = bridge
            .bridge_uri
            .as_deref()
            .expect("validated bridge requires its URI");
        if !asset_name(uri, "bridges") {
            return Err(OpenError::Asset(uri.into()));
        }
        references += 1;
        roster.insert(uri);
    }
    if references >= MAX_ENTRIES
        || !roster
            .iter()
            .copied()
            .eq(members.keys().map(String::as_str))
    {
        return Err(OpenError::Manifest(
            "asset roster differs from ZIP members or exceeds its bound".into(),
        ));
    }

    let payload =
        serde_json::to_string(&musical).map_err(|error| OpenError::Manifest(error.to_string()))?;
    let controls = Arc::new(MinstrelControls::default());
    let mut clips = BTreeMap::new();
    let bundle = MinstrelProcess::from_sasplay_manifest_with_ppq(
        &payload,
        wire.timebase.ticks_per_quarter,
        RATE,
        42,
        Arc::clone(&controls),
        |uri| {
            if let Some(clip) = clips.get(uri) {
                return Ok(Arc::clone(clip));
            }
            let bytes = members
                .get(uri)
                .ok_or_else(|| PlayerError::Decode(uri.into()))?;
            if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
                return Err(PlayerError::Decode(format!("{uri}: expected WAV")));
            }
            let clip = Arc::new(AudioClip::decode_bytes(bytes)?);
            if clip.sample_rate != RATE {
                return Err(PlayerError::Decode(format!("{uri}: expected {RATE} Hz")));
            }
            clips.insert(uri.to_owned(), Arc::clone(&clip));
            Ok(clip)
        },
    )
    .map_err(OpenError::Stage)?;
    Ok(PreparedSong { bundle, controls })
}
