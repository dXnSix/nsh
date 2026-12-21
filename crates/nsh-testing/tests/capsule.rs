//! Integration tests for REQ-07: deterministic `.tinto-capsule.zip` replay
//! capsules with SHA-256 member verification and tamper detection.

use nsh_dev::protocol::TestErrorKind;
use nsh_testing::{
    capsule::{CAPSULE_SCHEMA_VERSION, CapsuleRecorder, read_capsule},
    failure_packet::{FailurePacket, FailurePacketInput},
};

#[test]
fn capsule_roundtrip_verifies_hashes_and_detects_tampering() {
    let dir = std::env::temp_dir().join(format!(
        "nsh-testing-req07-capsule-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut recorder = CapsuleRecorder::new("abc1234", "checkout", "checkout/pay", 42);
    recorder.record_clock_tick(16);
    recorder.record_clock_tick(32);
    recorder.record_input(16, "press", serde_json::json!({"selector": "id:pay"}));
    recorder.record_network_envelope(
        "POST",
        "https://api.example.test/pay",
        200,
        Some(br#"{"ok":true}"#),
    );
    recorder.record_keyframe("after-press.png", vec![137, 80, 78, 71, 13, 10, 26, 10]);

    let (mut packet, svg) = FailurePacket::build_with_svg(&FailurePacketInput {
        test_id: "checkout/pay",
        error_kind: Some(TestErrorKind::TimedOut),
        message: "timed out waiting for receipt",
        selector: Some("id:receipt"),
        viewport_width: 390.0,
        viewport_height: 844.0,
        ..Default::default()
    });

    let zip_path = dir.join("checkout-pay.tinto-capsule.zip");
    let manifest = recorder
        .write_zip(&zip_path, Some(&mut packet), Some(&svg))
        .expect("write capsule");

    assert_eq!(manifest.schema_version, CAPSULE_SCHEMA_VERSION);
    assert_eq!(manifest.seed, 42);
    assert_eq!(manifest.clock_ticks, vec![16, 32]);
    assert_eq!(manifest.inputs.len(), 1);
    assert_eq!(manifest.network_envelopes.len(), 1);
    assert!(manifest.artifact_hashes.contains_key("failure-packet.json"));
    assert!(manifest.artifact_hashes.contains_key("wireframe.svg"));
    assert!(
        manifest
            .artifact_hashes
            .contains_key("keyframes/after-press.png")
    );

    let loaded = read_capsule(&zip_path).expect("read and verify capsule");
    assert_eq!(loaded.manifest, manifest);
    assert!(loaded.artifacts.contains_key("failure-packet.json"));
    assert!(loaded.artifacts.contains_key("wireframe.svg"));
    assert_eq!(
        loaded.artifacts.get("keyframes/after-press.png").unwrap(),
        &vec![137, 80, 78, 71, 13, 10, 26, 10]
    );

    // Determinism check: writing a second capsule produces identical hashes.
    let zip_path_2 = dir.join("checkout-pay-2.tinto-capsule.zip");
    let manifest_2 = recorder
        .write_zip(&zip_path_2, Some(&mut packet), Some(&svg))
        .expect("write second capsule");
    assert_eq!(manifest.artifact_hashes, manifest_2.artifact_hashes);

    // Tamper detection: alter a stored artifact while keeping original manifest.json.
    let tampered_path = dir.join("tampered.tinto-capsule.zip");
    {
        let file = std::fs::File::create(&tampered_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("manifest.json", opts).unwrap();
        std::io::Write::write_all(&mut zw, &serde_json::to_vec(&manifest).unwrap()).unwrap();
        for (name, mut bytes) in loaded.artifacts {
            if name == "wireframe.svg" {
                bytes.extend_from_slice(b"<!-- tampered -->");
            }
            zw.start_file(name, opts).unwrap();
            std::io::Write::write_all(&mut zw, &bytes).unwrap();
        }
        zw.finish().unwrap();
    }
    let err = read_capsule(&tampered_path).unwrap_err();
    assert!(
        err.contains("hash mismatch"),
        "expected hash mismatch on tampered capsule, got: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
