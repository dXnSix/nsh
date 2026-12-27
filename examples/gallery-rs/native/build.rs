//! Generates `colors`, `tints`, and `radius` constants directly from the
//! shared W3C DTCG 2025.10 gallery token pack (`examples/nsh-gallery-ui/`),
//! eliminating hardcoded shadow-palette drift.

use std::{collections::BTreeMap, env, fs, path::PathBuf};

use serde_json::Value;

const COLOR_MAP: &[(&str, &str)] = &[
    ("BACKGROUND", "background"),
    ("SURFACE", "card"),
    ("INSET", "inset"),
    ("RAISED", "raised"),
    ("BORDER", "border"),
    ("LINE", "line"),
    ("TEXT", "foreground"),
    ("MUTED", "muted-foreground"),
    ("FAINT", "faint"),
    ("ACCENT", "brand"),
    ("ACCENT_FILL", "brand-fill"),
    ("ON_ACCENT", "on-brand"),
    ("LIGHT", "primary"),
    ("ON_LIGHT", "primary-foreground"),
    ("TRACK", "track"),
    ("KNOB", "knob"),
    ("CODE", "code"),
    ("INFO", "info"),
    ("WARN", "warn"),
    ("DANGER", "destructive"),
    ("UP", "up"),
    ("DOWN", "down"),
];

const TINT_MAP: &[(&str, &str)] = &[
    ("ACCENT", "brand-tint"),
    ("INFO", "info-tint"),
    ("WARN", "warn-tint"),
    ("DANGER", "destructive-tint"),
    ("UP", "up-tint"),
    ("DOWN", "down-tint"),
];

const RADIUS_MAP: &[(&str, &str)] = &[
    ("CARD", "radius-card"),
    ("INSET", "radius"),
    ("CONTROL", "radius-control"),
];

fn load_map(path: &PathBuf) -> BTreeMap<String, Value> {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let json: Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
    json.as_object()
        .unwrap_or_else(|| panic!("{}: expected object", path.display()))
        .iter()
        .filter(|(k, _)| !k.starts_with('$'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn dtcg_color_rgba_u32(val: &Value) -> u32 {
    let obj = val.as_object().expect("DTCG color must be object");
    let hex = obj
        .get("hex")
        .and_then(Value::as_str)
        .expect("DTCG color must carry hex");
    let rgb = u32::from_str_radix(hex.trim_start_matches('#'), 16)
        .unwrap_or_else(|e| panic!("bad hex {hex}: {e}"));
    let alpha = obj
        .get("alpha")
        .and_then(Value::as_f64)
        .map(|a| (a.clamp(0.0, 1.0) * 255.0).round() as u32)
        .unwrap_or(0xff);
    (rgb << 8) | alpha
}

fn resolve_value<'a>(
    name: &str,
    map: &'a BTreeMap<String, Value>,
    depth: usize,
) -> &'a Value {
    assert!(depth < 16, "alias cycle resolving {name}");
    let entry = map
        .get(name)
        .unwrap_or_else(|| panic!("missing DTCG token `{name}`"));
    let val = entry
        .get("$value")
        .unwrap_or_else(|| panic!("token `{name}` missing $value"));
    if let Some(s) = val.as_str()
        && let Some(target) = s.strip_prefix('{').and_then(|rest| rest.strip_suffix('}'))
    {
        return resolve_value(target, map, depth + 1);
    }
    val
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ui_dir = manifest.join("../../nsh-gallery-ui");
    let base_path = ui_dir.join("gallery.base.tokens.json");
    let light_path = ui_dir.join("gallery.light.tokens.json");
    let dark_path = ui_dir.join("gallery.dark.tokens.json");

    for path in [&base_path, &light_path, &dark_path] {
        println!("cargo::rerun-if-changed={}", path.display());
    }

    let base = load_map(&base_path);
    let mut light = base.clone();
    light.extend(load_map(&light_path));
    let mut dark = base;
    dark.extend(load_map(&dark_path));

    let mut out = String::new();
    out.push_str("pub(crate) mod colors {\n    use super::{AdaptiveColor, rgba, tone};\n\n");
    for (rust_name, key) in COLOR_MAP {
        let l = dtcg_color_rgba_u32(resolve_value(key, &light, 0));
        let d = dtcg_color_rgba_u32(resolve_value(key, &dark, 0));
        out.push_str(&format!(
            "    pub(crate) const {rust_name}: AdaptiveColor = tone(rgba(0x{l:08x}), rgba(0x{d:08x}));\n"
        ));
    }
    out.push_str("}\n\npub(crate) mod tints {\n    use super::{AdaptiveColor, rgba, tone};\n\n");
    for (rust_name, key) in TINT_MAP {
        let l = dtcg_color_rgba_u32(resolve_value(key, &light, 0));
        let d = dtcg_color_rgba_u32(resolve_value(key, &dark, 0));
        out.push_str(&format!(
            "    pub(crate) const {rust_name}: AdaptiveColor = tone(rgba(0x{l:08x}), rgba(0x{d:08x}));\n"
        ));
    }
    out.push_str("}\n\npub(crate) mod radius {\n");
    for (rust_name, key) in RADIUS_MAP {
        let n = resolve_value(key, &light, 0)
            .as_f64()
            .unwrap_or_else(|| panic!("token `{key}` must be number"));
        out.push_str(&format!("    pub(crate) const {rust_name}: f32 = {n:.1};\n"));
    }
    out.push_str("}\n");

    let out_path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("gallery_tokens.rs");
    fs::write(&out_path, out).unwrap_or_else(|e| panic!("write {}: {e}", out_path.display()));
}
