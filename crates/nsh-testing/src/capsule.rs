//! Deterministic replay capsule recorder and reader (`.tinto-capsule.zip`).
//!
//! Archives inputs, `ManualClock` ticks, network/host envelopes, Failure Packet,
//! wireframe SVG, and keyframes into a content-addressed ZIP archive whose
//! `manifest.json` matches `tinto_devtools_protocol` v1.1 `ReplayCapsuleManifest`.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{Read as _, Write as _},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::failure_packet::{FailurePacket, redact_secrets};

/// Canonical schema version for [`ReplayCapsuleManifest`].
pub const CAPSULE_SCHEMA_VERSION: u32 = 1;

/// One recorded input event inside a deterministic replay capsule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayInputEvent {
    /// Monotonic step or clock tick index.
    pub tick: u64,
    /// Step or action kind (`press`, `type`, `wheel`, `clock`, …).
    pub kind: String,
    /// Redacted structured payload.
    #[serde(default)]
    pub payload: Value,
}

/// One recorded network or host envelope digest inside a replay capsule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayNetworkEnvelope {
    /// HTTP method or host channel verb (`GET`, `POST`, `HOST_CALL`, …).
    pub method: String,
    /// Redacted target URL or channel name.
    pub url: String,
    /// HTTP status code (`0` for host/transport failure).
    pub status: u16,
    /// Optional SHA-256 digest of the response body (`"sha256:<hex>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_sha256: Option<String>,
}

/// Content-addressed manifest stored at the root of a `.tinto-capsule.zip` archive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCapsuleManifest {
    /// Schema version (`1`).
    pub schema_version: u32,
    /// Git commit SHA (or `"unknown"` outside a repo).
    pub git_sha: String,
    /// Test suite or file name.
    pub suite: String,
    /// Test identifier.
    pub test_id: String,
    /// Deterministic PRNG/clock seed.
    pub seed: u64,
    /// Recorded `ManualClock` ticks in milliseconds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clock_ticks: Vec<u64>,
    /// Recorded input events in chronological order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<ReplayInputEvent>,
    /// Recorded network and host envelopes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network_envelopes: Vec<ReplayNetworkEnvelope>,
    /// SHA-256 digest (`"sha256:<hex>"`) of every non-manifest archive member.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub artifact_hashes: BTreeMap<String, String>,
}

/// Records inputs, clock ticks, network envelopes, and keyframes for a test run,
/// writing a deterministic `.tinto-capsule.zip` on failure.
#[derive(Debug, Clone)]
pub struct CapsuleRecorder {
    git_sha: String,
    suite: String,
    test_id: String,
    seed: u64,
    clock_ticks: Vec<u64>,
    inputs: Vec<ReplayInputEvent>,
    network_envelopes: Vec<ReplayNetworkEnvelope>,
    keyframes: BTreeMap<String, Vec<u8>>,
}

impl CapsuleRecorder {
    /// Creates a new recorder for one test execution.
    pub fn new(
        git_sha: impl Into<String>,
        suite: impl Into<String>,
        test_id: impl Into<String>,
        seed: u64,
    ) -> Self {
        Self {
            git_sha: git_sha.into(),
            suite: suite.into(),
            test_id: test_id.into(),
            seed,
            clock_ticks: Vec::new(),
            inputs: Vec::new(),
            network_envelopes: Vec::new(),
            keyframes: BTreeMap::new(),
        }
    }

    /// Records one `ManualClock` tick value in milliseconds.
    pub fn record_clock_tick(&mut self, tick_ms: u64) {
        self.clock_ticks.push(tick_ms);
    }

    /// Records one input event.
    pub fn record_input(&mut self, tick: u64, kind: impl Into<String>, payload: Value) {
        self.inputs.push(ReplayInputEvent {
            tick,
            kind: kind.into(),
            payload,
        });
    }

    /// Records one network or host envelope.
    pub fn record_network_envelope(
        &mut self,
        method: impl Into<String>,
        url: impl AsRef<str>,
        status: u16,
        body: Option<&[u8]>,
    ) {
        self.network_envelopes.push(ReplayNetworkEnvelope {
            method: method.into(),
            url: redact_secrets(url.as_ref()),
            status,
            body_sha256: body.map(sha256_prefixed),
        });
    }

    /// Adds a named keyframe artifact (stored under `keyframes/<name>`).
    pub fn record_keyframe(&mut self, name: impl Into<String>, bytes: Vec<u8>) {
        self.keyframes.insert(name.into(), bytes);
    }

    /// Writes a deterministic `.tinto-capsule.zip` archive to `path`, returning
    /// the written [`ReplayCapsuleManifest`].
    pub fn write_zip(
        &self,
        path: &Path,
        failure_packet: Option<&mut FailurePacket>,
        wireframe_svg: Option<&str>,
    ) -> std::io::Result<ReplayCapsuleManifest> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let mut members: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        if let Some(packet) = failure_packet {
            let json = packet
                .to_bounded_json()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            members.insert("failure-packet.json".to_owned(), json.into_bytes());
        }
        if let Some(svg) = wireframe_svg {
            members.insert("wireframe.svg".to_owned(), svg.as_bytes().to_vec());
        }
        for (name, bytes) in &self.keyframes {
            let entry_name = if name.starts_with("keyframes/") {
                name.clone()
            } else {
                format!("keyframes/{name}")
            };
            members.insert(entry_name, bytes.clone());
        }

        let artifact_hashes: BTreeMap<String, String> = members
            .iter()
            .map(|(name, bytes)| (name.clone(), sha256_prefixed(bytes)))
            .collect();

        let manifest = ReplayCapsuleManifest {
            schema_version: CAPSULE_SCHEMA_VERSION,
            git_sha: self.git_sha.clone(),
            suite: self.suite.clone(),
            test_id: self.test_id.clone(),
            seed: self.seed,
            clock_ticks: self.clock_ticks.clone(),
            inputs: self.inputs.clone(),
            network_envelopes: self.network_envelopes.clone(),
            artifact_hashes,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let file = std::fs::File::create(path)?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(DateTime::default_for_write());

        zip.start_file("manifest.json", opts)
            .map_err(std::io::Error::other)?;
        zip.write_all(&manifest_bytes)?;

        for (name, bytes) in &members {
            zip.start_file(name, opts).map_err(std::io::Error::other)?;
            zip.write_all(bytes)?;
        }
        zip.finish().map_err(std::io::Error::other)?;
        Ok(manifest)
    }
}

/// Contents decoded from a `.tinto-capsule.zip` archive.
#[derive(Debug, Clone)]
pub struct LoadedCapsule {
    /// Decoded root manifest.
    pub manifest: ReplayCapsuleManifest,
    /// Raw bytes of every non-manifest member, verified against `manifest.artifact_hashes`.
    pub artifacts: BTreeMap<String, Vec<u8>>,
}

/// Reads and verifies the SHA-256 digests of every member inside `path`.
pub fn read_capsule(path: &Path) -> Result<LoadedCapsule, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("invalid capsule zip: {e}"))?;

    let mut manifest_bytes = None;
    let mut artifacts = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry {i}: {e}"))?;
        let name = entry
            .name()
            .map_err(|e| format!("zip entry {i} name: {e}"))?
            .into_owned();
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("read {name}: {e}"))?;
        if name == "manifest.json" {
            manifest_bytes = Some(buf);
        } else {
            artifacts.insert(name, buf);
        }
    }

    let manifest_bytes =
        manifest_bytes.ok_or_else(|| "capsule missing manifest.json".to_owned())?;
    let manifest: ReplayCapsuleManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("invalid manifest.json: {e}"))?;

    for (name, expected_hash) in &manifest.artifact_hashes {
        let bytes = artifacts
            .get(name)
            .ok_or_else(|| format!("capsule missing artifact listed in manifest: {name}"))?;
        let actual_hash = sha256_prefixed(bytes);
        if &actual_hash != expected_hash {
            return Err(format!(
                "capsule hash mismatch for {name}: expected {expected_hash}, got {actual_hash}"
            ));
        }
    }

    Ok(LoadedCapsule {
        manifest,
        artifacts,
    })
}

/// Computes `"sha256:<lowercase-hex>"` over `bytes`.
pub fn sha256_prefixed(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + digest.len() * 2);
    out.push_str("sha256:");
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
