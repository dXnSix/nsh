//! Integration tests for hybrid native+TSX single-specifier modules and
//! Cargo-linked `nshm` TSX/tokens/sideEffects discovery.

use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use nsh_bundler::{BundleOptions, bundle, bundle_hot, nshm};
use nsh_core::element::description::{ExportDescription, ExportKind, SetDescription};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nsh-hybrid-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn foo_bar_set() -> SetDescription {
    let mut set = SetDescription::from(&nsh_core::element::Registry::ui_set("foo/bar"));
    set.exports.push(ExportDescription {
        name: "NativeSlot".to_owned(),
        kind: ExportKind::Component,
    });
    set.exports.push(ExportDescription {
        name: "ShadowedWidget".to_owned(),
        kind: ExportKind::Component,
    });
    set
}

#[test]
fn hybrid_module_bundles_native_and_tsx_under_one_specifier_without_cycles() {
    let root = temp_dir("bundle");
    let app = root.join("app");
    let pkg = root.join("foo-bar");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(pkg.join("src")).unwrap();

    // TSX component inside `foo/bar` imports the native component from `"foo/bar"` directly.
    fs::write(
        pkg.join("src/TsxButton.tsx"),
        r#"import { View, Text } from "nsh";
import { NativeSlot } from "foo/bar";

export function TsxButton(props: { label: string }) {
  return (
    <View>
      <Text>{props.label}</Text>
      <NativeSlot name="icon" />
    </View>
  );
}
"#,
    )
    .unwrap();

    // TSX component shadowing a native component name.
    fs::write(
        pkg.join("src/ShadowedWidget.tsx"),
        r#"import { Text } from "nsh";

export function ShadowedWidget() {
  return <Text>tsx-shadowed-widget</Text>;
}
"#,
    )
    .unwrap();

    fs::write(
        pkg.join("src/index.tsx"),
        r#"export { TsxButton } from "./TsxButton";
export { ShadowedWidget } from "./ShadowedWidget";
"#,
    )
    .unwrap();

    fs::write(
        app.join("nsh.json"),
        r#"{ "name": "Hybrid App", "version": "0.1.0" }"#,
    )
    .unwrap();
    fs::write(
        app.join(nshm::LOCK),
        r#"{ "version": 2, "packages": [
            { "name": "foo-bar", "path": "../foo-bar", "module": "foo/bar", "exports": { "foo/bar": "src/index.tsx" } }
        ] }"#,
    )
    .unwrap();
    fs::write(
        app.join("App.tsx"),
        r#"import { View, mount } from "nsh";
import { NativeSlot, TsxButton, ShadowedWidget } from "foo/bar";

function App() {
  return (
    <View>
      <NativeSlot name="header" />
      <TsxButton label="Click me" />
      <ShadowedWidget />
    </View>
  );
}

mount(App);
"#,
    )
    .unwrap();

    let ui_sets = vec![foo_bar_set()];

    // 1. ESM production/standard bundle.
    let esm = bundle(&BundleOptions {
        entry: app.join("App.tsx"),
        minify: false,
        split: false,
        ui_sets: ui_sets.clone(),
        ..Default::default()
    })
    .expect("hybrid ESM bundle should succeed");

    assert!(
        esm.natives.contains(&"foo/bar".to_owned()),
        "natives should contain foo/bar: {:?}",
        esm.natives
    );
    assert!(
        esm.code.contains("from \"foo/bar\"") || esm.code.contains("from 'foo/bar'"),
        "bundle should keep external native import from foo/bar:\n{}",
        esm.code
    );
    assert!(
        esm.code.contains("tsx-shadowed-widget"),
        "bundle should inline TSX ShadowedWidget:\n{}",
        esm.code
    );
    assert!(
        esm.code.contains("Click me"),
        "bundle should inline TSX TsxButton:\n{}",
        esm.code
    );
    let used_foo_bar = esm
        .native_use
        .imports
        .get("foo/bar")
        .expect("native_use should record foo/bar");
    assert!(
        used_foo_bar.has("NativeSlot"),
        "native_use should include NativeSlot: {used_foo_bar:?}"
    );
    assert!(
        !used_foo_bar.has("ShadowedWidget"),
        "shadowed TSX symbol should not be imported from native foo/bar: {used_foo_bar:?}"
    );
    assert!(
        !used_foo_bar.has("TsxButton"),
        "TSX-only symbol should not be imported from native foo/bar: {used_foo_bar:?}"
    );

    // 2. Hot CJS bundle (preserve_modules).
    let hot = bundle_hot(&app.join("App.tsx"), &ui_sets).expect("hybrid hot bundle should succeed");

    assert!(
        hot.natives().contains(&"foo/bar".to_owned()),
        "hot natives should contain foo/bar: {:?}",
        hot.natives()
    );
    let (hot_script, _) = hot.script();
    assert!(
        hot_script.contains("from \"foo/bar\""),
        "hot script should preload native foo/bar:\n{hot_script}"
    );
    assert!(
        hot_script.contains("require(\"foo/bar\")"),
        "internal TSX file should require native foo/bar directly (no hybrid cycle):\n{hot_script}"
    );
    assert!(
        hot_script.contains("hybrid") && hot_script.contains("NativeSlot"),
        "hot script should contain hybrid virtual chunk re-exporting NativeSlot:\n{hot_script}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cargo_linked_nshm_exports_tokens_and_side_effects_are_discovered() {
    let root = temp_dir("cargo-discovery");
    let app = root.join("app");
    let lib = root.join("foo_lib");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::create_dir_all(lib.join("assets/themes")).unwrap();

    // Workspace Cargo.toml so `cargo metadata --offline` resolves the local path dependency
    // with zero network access.
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"foo_lib\"]\n",
    )
    .unwrap();
    fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"demo_app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nfoo_lib = { path = \"../foo_lib\" }\n",
    )
    .unwrap();
    fs::write(app.join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    fs::write(
        app.join("nsh.json"),
        r#"{ "name": "Demo App", "version": "0.1.0", "rust": "." }"#,
    )
    .unwrap();
    fs::write(
        app.join("App.tsx"),
        r#"import { View, mount } from "nsh";
import { TsxBadge } from "foo/bar";

mount(() => (
  <View>
    <TsxBadge text="cargo-discovered" />
  </View>
));
"#,
    )
    .unwrap();

    fs::write(
        lib.join("Cargo.toml"),
        "[package]\nname = \"foo_lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(lib.join("src/lib.rs"), "pub fn lib_fn() {}\n").unwrap();
    fs::write(
        lib.join("nsh.json"),
        r#"{
  "name": "foo_lib",
  "version": "0.1.0",
  "sideEffects": false,
  "tokens": "assets/themes/foo.tokens.json",
  "exports": {
    "foo/bar": "src/index.tsx"
  }
}"#,
    )
    .unwrap();
    fs::write(
        lib.join("assets/themes/foo.tokens.json"),
        r##"{ "foo": { "accent": { "$type": "color", "$value": "#ff0000" } } }"##,
    )
    .unwrap();
    fs::write(
        lib.join("src/index.tsx"),
        r#"import { Text } from "nsh";
export function TsxBadge(props: { text: string }) {
  return <Text>{props.text}</Text>;
}
"#,
    )
    .unwrap();

    // No `nsh.lock` exists in `app`: everything must come from Cargo metadata.
    assert!(!app.join(nshm::LOCK).exists());

    let found_exports = nshm::exports(&app).expect("cargo exports discovery");
    assert_eq!(found_exports.len(), 1, "{found_exports:?}");
    assert_eq!(found_exports[0].0, "foo/bar");
    assert!(
        found_exports[0].1.ends_with("src/index.tsx")
            || found_exports[0].1.ends_with("src\\index.tsx"),
        "{:?}",
        found_exports[0].1
    );

    let found_tokens = nshm::tokens(&app).expect("cargo tokens discovery");
    assert_eq!(found_tokens.len(), 1, "{found_tokens:?}");
    assert_eq!(found_tokens[0].0, "foo_lib");
    assert!(
        found_tokens[0].1.ends_with("assets/themes/foo.tokens.json")
            || found_tokens[0]
                .1
                .ends_with("assets\\themes\\foo.tokens.json"),
        "{:?}",
        found_tokens[0].1
    );

    let found_se = nshm::side_effects(&app).expect("cargo sideEffects discovery");
    assert_eq!(found_se.len(), 1, "{found_se:?}");
    assert_eq!(found_se[0].1, nshm::SideEffects::Bool(false));

    // Bundling App.tsx resolves `"foo/bar"` directly via Cargo discovery.
    let bundled = bundle(&BundleOptions {
        entry: app.join("App.tsx"),
        minify: false,
        split: false,
        ui_sets: Vec::new(),
        ..Default::default()
    })
    .expect("bundling via Cargo-discovered TSX nshm should succeed");
    assert!(
        bundled.code.contains("cargo-discovered"),
        "bundled code should contain TSX from Cargo-linked nshm:\n{}",
        bundled.code
    );

    let _ = fs::remove_dir_all(&root);
}
