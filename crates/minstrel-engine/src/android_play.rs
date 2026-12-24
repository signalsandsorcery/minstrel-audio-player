//! Bounded Android Google Play readiness pins and SAF `content://` URI `.sasplay` snapshot contract.
//!
//! Pure-Rust specification and validation seam for the `minstrel-android` wrapper over
//! `aethergate-android` (`AAudioLifecycleAdapter` / `AAudioCallbackOwner`) without requiring an
//! Android SDK, NDK, or Gradle build on the host.

use std::fmt;

/// Stable reverse-DNS Android application ID for Minstrel.
pub const ANDROID_APPLICATION_ID: &str = "com.signalsandsorcery.minstrel";

/// Minimum Android API level required for `libaaudio.so` and `mediaPlayback` foreground service.
pub const ANDROID_MIN_SDK: u32 = 26;

/// Target Android API level pinned for Google Play readiness (Android 16).
pub const ANDROID_TARGET_SDK: u32 = 36;

/// Maximum bounded size (64 MiB) accepted when materializing a SAF `content://` `.sasplay` snapshot.
pub const MAX_SAF_SNAPSHOT_BYTES: u64 = crate::song::PHONE.stored_bytes;

/// Google Play App Signing model for the Android release candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayAppSigningMode {
    /// Enrolled in Play App Signing using a dedicated upload key.
    PlayAppSigningWithUploadKey,
}

impl fmt::Display for PlayAppSigningMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlayAppSigningMode::PlayAppSigningWithUploadKey => {
                write!(f, "PlayAppSigningWithUploadKey")
            }
        }
    }
}

/// Google Play Data safety declaration inputs for offline `.sasplay` playback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidDataSafetyDeclaration {
    /// Whether the app collects personal or user data.
    pub collects_personal_data: bool,
    /// Whether the app shares any data with third parties.
    pub shares_data_with_third_parties: bool,
    /// Whether the app initiates network transfers during playback.
    pub network_data_flows: bool,
    /// Declared Android manifest permissions (scoped to foreground playback only).
    pub permissions: &'static [&'static str],
    /// Local retention and deletion behavior for staged snapshots.
    pub retention_behavior: &'static str,
}

/// Pinned Google Play readiness metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidPlayReadiness {
    /// Stable application ID.
    pub application_id: &'static str,
    /// Minimum supported Android SDK.
    pub min_sdk: u32,
    /// Target Android SDK for Play submission.
    pub target_sdk: u32,
    /// Supported native ABI targets.
    pub abi_targets: &'static [&'static str],
    /// Foreground service type used for screen-off playback.
    pub foreground_service_type: &'static str,
    /// Play App Signing mode.
    pub signing_mode: PlayAppSigningMode,
    /// Upload-key SHA-256 fingerprint hex (populated at signing time by release owner).
    pub upload_key_sha256: Option<String>,
    /// Data safety inputs.
    pub data_safety: AndroidDataSafetyDeclaration,
}

impl Default for AndroidPlayReadiness {
    fn default() -> Self {
        Self {
            application_id: ANDROID_APPLICATION_ID,
            min_sdk: ANDROID_MIN_SDK,
            target_sdk: ANDROID_TARGET_SDK,
            abi_targets: &["arm64-v8a", "armeabi-v7a"],
            foreground_service_type: "mediaPlayback",
            signing_mode: PlayAppSigningMode::PlayAppSigningWithUploadKey,
            upload_key_sha256: None,
            data_safety: AndroidDataSafetyDeclaration {
                collects_personal_data: false,
                shares_data_with_third_parties: false,
                network_data_flows: false,
                permissions: &[
                    "android.permission.FOREGROUND_SERVICE",
                    "android.permission.FOREGROUND_SERVICE_MEDIA_PLAYBACK",
                ],
                retention_behavior: "App-private staged cache only; cleared on replacement or uninstall.",
            },
        }
    }
}

impl AndroidPlayReadiness {
    /// Formats a deterministic YAML summary.
    pub fn to_qualification_yaml(&self) -> String {
        let signer = self
            .upload_key_sha256
            .as_deref()
            .unwrap_or("PENDING_MAC_A_UPLOAD_KEY");
        format!(
            "platform: android\n\
             channel: play_internal\n\
             package_or_bundle_id: {}\n\
             min_sdk: {}\n\
             target_sdk: {}\n\
             abi_targets: [{}]\n\
             foreground_service_type: {}\n\
             signing_mode: {}\n\
             upload_key_sha256: {}\n\
             collects_personal_data: {}\n\
             shares_data_with_third_parties: {}\n\
             network_data_flows: {}\n\
             permissions: [{}]\n",
            self.application_id,
            self.min_sdk,
            self.target_sdk,
            self.abi_targets.join(", "),
            self.foreground_service_type,
            self.signing_mode,
            signer,
            self.data_safety.collects_personal_data,
            self.data_safety.shares_data_with_third_parties,
            self.data_safety.network_data_flows,
            self.data_safety.permissions.join(", "),
        )
    }
}

/// Refusal reasons for bounded Android SAF `content://` `.sasplay` snapshot admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AndroidSafRejectReason {
    /// URI does not use the `content://` scheme.
    InvalidScheme,
    /// URI has an empty authority or path.
    MissingAuthorityOrPath,
    /// URI contains path traversal segments (`..`).
    PathTraversal,
    /// Display filename extension is not `.sasplay` or `.zip`.
    UnsupportedExtension,
    /// Snapshot payload is empty (0 bytes).
    EmptyPayload,
    /// Snapshot payload exceeds [`MAX_SAF_SNAPSHOT_BYTES`].
    ExceedsMaxBytes {
        /// Reported byte length.
        actual: u64,
        /// Configured ceiling.
        max: u64,
    },
    /// Snapshot digest does not match expected SHA-256 hex.
    DigestMismatch {
        /// Expected digest.
        expected: String,
        /// Observed digest.
        actual: String,
    },
}

impl fmt::Display for AndroidSafRejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AndroidSafRejectReason::InvalidScheme => write!(f, "SAF URI must use content://"),
            AndroidSafRejectReason::MissingAuthorityOrPath => {
                write!(f, "SAF content:// URI missing authority or document path")
            }
            AndroidSafRejectReason::PathTraversal => {
                write!(f, "SAF URI contains disallowed '..' traversal segment")
            }
            AndroidSafRejectReason::UnsupportedExtension => {
                write!(f, "SAF document must have .sasplay or .zip extension")
            }
            AndroidSafRejectReason::EmptyPayload => write!(f, "SAF snapshot payload is empty"),
            AndroidSafRejectReason::ExceedsMaxBytes { actual, max } => {
                write!(f, "SAF snapshot {actual} B exceeds max {max} B")
            }
            AndroidSafRejectReason::DigestMismatch { expected, actual } => {
                write!(f, "SAF snapshot digest mismatch: {actual} !== {expected}")
            }
        }
    }
}

/// Input descriptor produced by Android `ContentResolver` + `OpenableColumns` for a picked `.sasplay` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidSafSnapshotRequest {
    /// Android Storage Access Framework `content://` URI.
    pub content_uri: String,
    /// Optional `OpenableColumns.DISPLAY_NAME` reported by the document provider.
    pub display_name: Option<String>,
    /// Reported byte length of the snapshot stream.
    pub reported_bytes: u64,
    /// Observed SHA-256 hex digest of the staged snapshot bytes.
    pub sha256_hex: String,
    /// Optional pinned SHA-256 hex digest required for sealed bundle admission.
    pub expected_sha256_hex: Option<String>,
}

/// SAF metadata admitted before reading and verifying the provider stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedSafMetadata {
    /// Validated `content://` URI.
    pub content_uri: String,
    /// Reported byte length (`1..=MAX_SAF_SNAPSHOT_BYTES`).
    pub byte_len: u64,
    /// Claimed SHA-256 hex digest.
    pub sha256_hex: String,
}

/// Validates and admits a bounded SAF `content://` `.sasplay` snapshot request.
pub fn validate_saf_snapshot_request(
    req: &AndroidSafSnapshotRequest,
) -> Result<AdmittedSafMetadata, AndroidSafRejectReason> {
    let rest = req
        .content_uri
        .strip_prefix("content://")
        .ok_or(AndroidSafRejectReason::InvalidScheme)?;
    let slash_idx = rest
        .find('/')
        .ok_or(AndroidSafRejectReason::MissingAuthorityOrPath)?;
    let authority = &rest[..slash_idx];
    let doc_path = &rest[slash_idx + 1..];
    if authority.is_empty() || doc_path.is_empty() {
        return Err(AndroidSafRejectReason::MissingAuthorityOrPath);
    }
    if doc_path
        .split('/')
        .any(|seg| seg == ".." || seg == "%2e%2e" || seg == "%2E%2E")
    {
        return Err(AndroidSafRejectReason::PathTraversal);
    }
    if let Some(name) = req.display_name.as_deref() {
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".sasplay") && !lower.ends_with(".zip") {
            return Err(AndroidSafRejectReason::UnsupportedExtension);
        }
    }
    if req.reported_bytes == 0 {
        return Err(AndroidSafRejectReason::EmptyPayload);
    }
    if req.reported_bytes > MAX_SAF_SNAPSHOT_BYTES {
        return Err(AndroidSafRejectReason::ExceedsMaxBytes {
            actual: req.reported_bytes,
            max: MAX_SAF_SNAPSHOT_BYTES,
        });
    }
    if let Some(expected) = req.expected_sha256_hex.as_deref()
        && !expected.eq_ignore_ascii_case(&req.sha256_hex)
    {
        return Err(AndroidSafRejectReason::DigestMismatch {
            expected: expected.to_string(),
            actual: req.sha256_hex.clone(),
        });
    }
    Ok(AdmittedSafMetadata {
        content_uri: req.content_uri.clone(),
        byte_len: req.reported_bytes,
        sha256_hex: req.sha256_hex.to_ascii_lowercase(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_req() -> AndroidSafSnapshotRequest {
        AndroidSafSnapshotRequest {
            content_uri: "content://com.android.externalstorage.documents/document/primary%3ADownload%2Fdemo.sasplay".into(),
            display_name: Some("demo.sasplay".into()),
            reported_bytes: 1_155_362,
            sha256_hex: "7effa261a4bb88a8b1685aa1670a143b73a6ccce4421506eb9164008c3bfac13".into(),
            expected_sha256_hex: Some(
                "7effa261a4bb88a8b1685aa1670a143b73a6ccce4421506eb9164008c3bfac13".into(),
            ),
        }
    }

    #[test]
    fn play_readiness_pins_application_id_target_sdk_and_zero_storage_permissions() {
        let readiness = AndroidPlayReadiness::default();
        assert_eq!(readiness.application_id, "com.signalsandsorcery.minstrel");
        assert_eq!(readiness.min_sdk, 26);
        assert_eq!(readiness.target_sdk, 36);
        assert_eq!(readiness.foreground_service_type, "mediaPlayback");
        assert!(!readiness.data_safety.collects_personal_data);
        assert!(!readiness.data_safety.shares_data_with_third_parties);
        assert!(!readiness.data_safety.network_data_flows);
        assert!(
            readiness
                .data_safety
                .permissions
                .iter()
                .all(|p| !p.contains("STORAGE"))
        );

        let yaml = readiness.to_qualification_yaml();
        assert!(yaml.contains("package_or_bundle_id: com.signalsandsorcery.minstrel"));
        assert!(yaml.contains("target_sdk: 36"));
        assert!(yaml.contains("PlayAppSigningWithUploadKey"));
    }

    #[test]
    fn saf_contract_admits_valid_content_uri_and_rejects_unsafe_or_oversized_inputs() {
        let ok = validate_saf_snapshot_request(&valid_req()).expect("valid SAF URI");
        assert_eq!(ok.byte_len, 1_155_362);

        let mut bad_scheme = valid_req();
        bad_scheme.content_uri = "file:///sdcard/demo.sasplay".into();
        assert_eq!(
            validate_saf_snapshot_request(&bad_scheme),
            Err(AndroidSafRejectReason::InvalidScheme)
        );

        let mut traversal = valid_req();
        traversal.content_uri = "content://com.example.docs/../secret.sasplay".into();
        assert_eq!(
            validate_saf_snapshot_request(&traversal),
            Err(AndroidSafRejectReason::PathTraversal)
        );

        let mut bad_ext = valid_req();
        bad_ext.display_name = Some("notes.txt".into());
        assert_eq!(
            validate_saf_snapshot_request(&bad_ext),
            Err(AndroidSafRejectReason::UnsupportedExtension)
        );

        let mut empty = valid_req();
        empty.reported_bytes = 0;
        assert_eq!(
            validate_saf_snapshot_request(&empty),
            Err(AndroidSafRejectReason::EmptyPayload)
        );

        let mut too_big = valid_req();
        too_big.reported_bytes = MAX_SAF_SNAPSHOT_BYTES + 1;
        assert_eq!(
            validate_saf_snapshot_request(&too_big),
            Err(AndroidSafRejectReason::ExceedsMaxBytes {
                actual: MAX_SAF_SNAPSHOT_BYTES + 1,
                max: MAX_SAF_SNAPSHOT_BYTES,
            })
        );
    }
}
