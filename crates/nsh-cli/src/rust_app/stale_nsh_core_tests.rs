use super::stale_nsh_core;

/// A workspace's `Cargo.lock` with an nshm built for nsh 0.8 beside
/// this nsh's `nsh-core`: the build links both, which `linked_twice`
/// stops, naming both versions.
#[test]
fn a_workspace_linking_two_nsh_core_is_stopped() {
    let dir = std::env::temp_dir().join(format!("nsh-linked-twice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lock = |versions: &[&str]| {
        let mut text = String::from("version = 4\n");
        for v in versions {
            text.push_str(&format!(
                "\n[[package]]\nname = \"nsh-core\"\nversion = \"{v}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
            ));
        }
        text.push_str("\n[[package]]\nname = \"nsh-core-extra\"\nversion = \"1.0.0\"\n");
        text
    };
    std::fs::write(dir.join("Cargo.lock"), lock(&["0.9.0", "0.8.1"])).unwrap();
    assert_eq!(
        super::nsh_core_versions(&lock(&["0.9.0", "0.8.1"])),
        ["0.9.0", "0.8.1"]
    );
    let message = super::linked_twice(&dir, None).expect("two nsh-core");
    assert!(message.contains("nsh-core 0.8.1 and 0.9.0"), "{message}");
    std::fs::write(dir.join("Cargo.lock"), lock(&["0.9.0"])).unwrap();
    assert!(super::linked_twice(&dir, None).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn names_an_nshm_built_for_another_nsh() {
    let metadata = serde_json::json!({ "packages": [
        { "name": "app", "version": "0.1.0", "dependencies": [
            { "name": "nsh-core", "req": "^0.7", "kind": null },
            { "name": "nsh-omarchy", "req": "^0.1", "kind": null }
        ]},
        { "name": "nsh-omarchy", "version": "0.1.1", "dependencies": [
            { "name": "nsh-core", "req": "^0.6", "kind": null }
        ]},
        { "name": "tool", "version": "1.0.0", "dependencies": [
            { "name": "nsh-core", "req": "^0.5", "kind": "dev" }
        ]}
    ]});
    let message = stale_nsh_core(&metadata, "0.7.0-nightly").unwrap();
    assert!(
        message.contains("nsh-omarchy 0.1.1 requires nsh-core ^0.6"),
        "{message}"
    );
    assert!(!message.contains("app"), "{message}");
    assert!(!message.contains("tool"), "{message}");
    assert!(message.contains("nsh 0.7"), "{message}");
    // On nsh 0.6 it is the app that is ahead.
    let older = stale_nsh_core(&metadata, "0.6.1").unwrap();
    assert!(
        older.contains("app 0.1.0 requires nsh-core ^0.7"),
        "{older}"
    );
    assert!(!older.contains("nsh-omarchy"), "{older}");
}

#[test]
fn an_nsh_behind_the_dependencies_points_at_nsh_upgrade() {
    let metadata = serde_json::json!({ "packages": [
        { "name": "app", "version": "0.1.0", "dependencies": [
            { "name": "nsh-core", "req": "^0.8.1", "kind": null }
        ]}
    ]});
    let message = stale_nsh_core(&metadata, "0.8.0").unwrap();
    assert!(message.contains("requires nsh-core ^0.8.1"), "{message}");
    assert!(message.contains("`nsh upgrade`"), "{message}");

    // A requirement this nsh is ahead of needs the dependencies raised
    // (`nsh update`), not a CLI upgrade.
    let behind = serde_json::json!({ "packages": [
        { "name": "app", "version": "0.1.0", "dependencies": [
            { "name": "nsh-core", "req": "^0.7", "kind": null }
        ]}
    ]});
    let message = stale_nsh_core(&behind, "0.8.0").unwrap();
    assert!(message.contains("requires nsh-core ^0.7"), "{message}");
    assert!(!message.contains("`nsh upgrade`"), "{message}");
    assert!(message.contains("`nsh update`"), "{message}");
}

#[test]
fn design_dylib_flag_is_opt_in_and_detects_windows_symbol_cap() {
    assert!(!super::parse_design_dylib_flag(None));
    assert!(!super::parse_design_dylib_flag(Some("")));
    assert!(!super::parse_design_dylib_flag(Some("0")));
    assert!(!super::parse_design_dylib_flag(Some("false")));
    assert!(super::parse_design_dylib_flag(Some("1")));
    assert!(super::parse_design_dylib_flag(Some("true")));
    assert!(super::parse_design_dylib_flag(Some("TRUE")));

    assert!(super::is_windows_symbol_limit_error(
        "LINK : fatal error LNK1189: library limit of 65535 objects exceeded"
    ));
    assert!(super::is_windows_symbol_limit_error(
        "lld-link: error: export ordinal too large: 65536"
    ));
    assert!(!super::is_windows_symbol_limit_error(
        "error[E0425]: cannot find value `foo` in this scope"
    ));
}

#[test]
fn rust_code_use_scans_listed_src_for_nsh_base_registry_and_by_name_but_ignores_tests() {
    let dir = std::env::temp_dir().join(format!("nsh-rust-part-use-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let native = dir.join("native");
    std::fs::create_dir_all(native.join("src")).unwrap();
    std::fs::create_dir_all(native.join("tests")).unwrap();
    // Test files calling `nsh_base::registry()` must not defeat release stripping.
    std::fs::write(
        native.join("tests/it.rs"),
        "fn test() { let _ = nsh_base::registry(); ComponentElement::by_name(dynamic); }",
    )
    .unwrap();
    let app = super::tests::app(&dir, &[("app_native", native.clone())], None);
    let lib = native.join("src/lib.rs");

    std::fs::write(
        &lib,
        "// §3.2 — multi-byte UTF-8 comment → must not panic\nfn ok() { let _ = ComponentElement::by_name(\"Select\"); }",
    )
    .unwrap();
    let found = super::rust_code_use(&app);
    assert!(!found.all_base_parts);
    assert!(!found.dynamic_by_name);
    assert_eq!(found.by_name_components, ["Select"]);

    std::fs::write(&lib, "fn ok() { let _ = nsh_base::registry(); }").unwrap();
    let found = super::rust_code_use(&app);
    assert!(found.all_base_parts);
    assert!(!found.dynamic_by_name);

    std::fs::write(
        &lib,
        "fn ok(name: &str) { let _ = ComponentElement::by_name(name); }",
    )
    .unwrap();
    let found = super::rust_code_use(&app);
    assert!(found.dynamic_by_name);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_lockfile_conflict_detector_matches_getrandom_conflict_and_ignores_unrelated_errors() {
    let getrandom_err = "\
error: failed to select a version for `getrandom`.\n\
    ... required by package `zip v9.9.0`\n\
versions that meet the requirements `^0.4` (locked to 0.4.3) are: 0.4.3\n\
all possible versions conflict with previously selected packages\n\
  previously selected package `getrandom v0.4.4`\n\
failed to select a version for `getrandom` which could resolve this conflict";
    let wrapped = crate::ui::failure("building 4 Rust crates failed", getrandom_err);
    assert!(super::is_stale_lockfile_conflict(&crate::ui::strip_ansi(
        &crate::ui::with_details(&wrapped)
    )));
    assert!(!super::is_stale_lockfile_conflict(
        "error: failed to select a version for `foo`.\nversions that meet `^1` are: 1.0.0"
    ));
    assert!(!super::is_stale_lockfile_conflict(
        "error[E0425]: cannot find value `x` in this scope"
    ));
}

/// Native release runners register only the parts reached by `NativeUse`
/// (both `#[native_module]` per-component parts and split-capable served
/// UI sets), while development / design hosts and `describe` always keep
/// full registration.
#[test]
fn native_release_runner_strips_unused_parts_while_dev_and_design_hosts_keep_all() {
    let dir = std::env::temp_dir().join(format!(
        "nsh-native-runner-stripping-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let ui_dir = dir.join("ui");
    std::fs::create_dir_all(&ui_dir).unwrap();
    let app = super::tests::app(&dir, &[("ui", ui_dir)], None);
    app.write_workspace().unwrap();

    let mk_part = |name: &str, exports: &[&str], set_level: bool| {
        let mut p = super::PartDescription::default();
        p.name = name.to_owned();
        p.exports = exports.iter().map(|e| (*e).to_owned()).collect();
        p.set_level = set_level;
        p
    };
    let described = [
        crate::web::AppSet {
            specifier: "app_ui".to_owned(),
            parts: vec![
                mk_part("__set", &["Host"], true),
                mk_part("OwnButton", &["OwnButton"], false),
                mk_part("UnusedOwn", &["UnusedOwn"], false),
            ],
            split_served_parts: vec![("acme/ui".into(), "__serve_0".into())],
            ..crate::web::AppSet::default()
        },
        crate::web::AppSet {
            specifier: "acme/ui".to_owned(),
            parts: vec![
                mk_part("button", &["Button"], false),
                mk_part("select", &["Select"], false),
                mk_part("tree", &["Tree"], false),
            ],
            split_package: Some("acme-ui".into()),
            served_by: Some("app_ui".into()),
            ..crate::web::AppSet::default()
        },
    ];
    let mut uses = nsh_bundler::NativeUse::default();
    uses.add(
        "import { OwnButton } from 'app_ui'; import { Button } from 'acme/ui'; OwnButton; Button;",
        |s| s == "app_ui" || s == "acme/ui" || s == "nsh/base",
    );
    let gates = crate::native_features::part_gates_of(
        Some(&uses),
        &[],
        &crate::native_features::RustCodeUse::default(),
        crate::package::PackageTarget::Windows,
        &described,
    );
    let mut resolved_split = std::collections::BTreeMap::new();
    resolved_split.insert(
        "acme-ui".to_owned(),
        "split_acme_ui = { package = \"acme-ui\", path = \"../acme-ui\", default-features = false }"
            .to_owned(),
    );

    // Release runner (`windows-app`): strips unused `nsh/base`, `app_ui`, and `acme/ui` parts.
    app.write_host_with(
        &app.workspace,
        "windows-app",
        "nsh-windows-app",
        "release runner",
        true,
        Some(&gates),
        &described,
        &resolved_split,
    )
    .unwrap();
    let release_main =
        std::fs::read_to_string(app.workspace.join("windows-app/main.rs")).unwrap();
    let release_toml =
        std::fs::read_to_string(app.workspace.join("windows-app/Cargo.toml")).unwrap();
    assert!(
        release_main.contains(
            "nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part])"
        ),
        "{release_main}"
    );
    assert!(
        release_main.contains("app_ui::__nsh_native_part___set(&mut set);"),
        "{release_main}"
    );
    assert!(
        release_main.contains("app_ui::__nsh_native_part_OwnButton(&mut set);"),
        "{release_main}"
    );
    assert!(
        !release_main.contains("UnusedOwn"),
        "unused component must not be registered:\n{release_main}"
    );
    assert!(
        !release_main.contains("set_app_ui()"),
        "whole set fn must not be called when split:\n{release_main}"
    );
    assert!(
        !release_main.contains("__serve_0"),
        "isolated split-served part must not be called when resolved:\n{release_main}"
    );
    assert!(
        release_main.contains(
            "split_acme_ui::set_of([split_acme_ui::parts::button as split_acme_ui::parts::Part])"
        ),
        "{release_main}"
    );
    assert!(
        !release_main.contains("split_acme_ui::parts::select")
            && !release_main.contains("split_acme_ui::parts::tree")
            && !release_main.contains("split_acme_ui::set()"),
        "{release_main}"
    );
    assert!(
        release_toml.contains("split_acme_ui = { package = \"acme-ui\""),
        "{release_toml}"
    );

    // Dev / design host (`windows-host`): NEVER strips even when `gates` is passed.
    app.write_host_with(
        &app.workspace,
        "windows-host",
        "nsh-windows-host",
        "development host",
        true,
        Some(&gates),
        &described,
        &resolved_split,
    )
    .unwrap();
    let host_main =
        std::fs::read_to_string(app.workspace.join("windows-host/main.rs")).unwrap();
    assert!(
        host_main.contains("vec![nsh_base::registry(), set_app_ui()]"),
        "dev/design host must always register full sets:\n{host_main}"
    );
    assert!(!host_main.contains("split_acme_ui::set_of"), "{host_main}");

    // Describe program always registers full sets + split verification.
    let describe_main =
        std::fs::read_to_string(app.workspace.join("describe/main.rs")).unwrap();
    assert!(
        describe_main.contains("describe_split(&[set_app_ui]"),
        "{describe_main}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
