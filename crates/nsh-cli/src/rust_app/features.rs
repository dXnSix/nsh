//! The Cargo features of the runners and hosts an app's Rust builds with.

use super::*;

/// Builds this command's development hosts optimized ([`RELEASE_HOSTS`]).
pub(crate) fn set_release_hosts() {
    RELEASE_HOSTS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The profile the generated workspace defines for a design tool's
/// optimized runs ([`DESIGN_HOST`], [`DESIGN_PROFILE_TOML`]).
pub(super) const DESIGN_PROFILE: &str = "design";

/// Opt-in env var (`NSH_DESIGN_DYLIB=1`, default OFF) that prototypes a local
/// Rust `dylib` wrapper crate (`design-dylib`) for desktop development hosts so
/// incremental app re-links dynamically link NSH's runtime crates instead of
/// statically re-linking them. Strictly experimental (Windows PE/COFF caps DLL
/// exports at 65,535 symbols).
const DESIGN_DYLIB_ENV: &str = "NSH_DESIGN_DYLIB";

pub(super) fn parse_design_dylib_flag(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

pub(super) fn design_dylib_enabled() -> bool {
    parse_design_dylib_flag(env::var(DESIGN_DYLIB_ENV).ok().as_deref())
}

/// Whether linker stderr indicates the Windows PE/COFF 65,535 DLL symbol-export
/// limit (MSVC `LNK1189` or `lld-link` export ordinal overflow).
pub(super) fn is_windows_symbol_limit_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("lnk1189")
        || lower.contains("export ordinal")
        || lower.contains("too many exported symbols")
        || (lower.contains("65535")
            && (lower.contains("symbol")
                || lower.contains("export")
                || lower.contains("library limit")))
}

/// Whether Cargo failed because a generated `.nsh/rust/Cargo.lock` pins a
/// stale patch version (for example `getrandom 0.4.3`) that now conflicts with
/// a newly raised minimum requirement (for example `getrandom 0.4.4`).
pub(super) fn is_stale_lockfile_conflict(stderr: &str) -> bool {
    stderr.contains("failed to select a version for")
        && stderr.contains("all possible versions conflict with previously selected packages")
        && stderr.contains("(locked to ")
}

/// Runs `cmd` against the generated workspace `workspace`. If Cargo fails due
/// to a stale generated `Cargo.lock` conflict, removes that generated lockfile
/// and retries once so Cargo re-resolves cleanly.
pub(super) fn run_workspace_cargo(
    workspace: &Path,
    cmd: &mut Command,
    what: &str,
) -> anyhow::Result<()> {
    match ui::cargo(cmd, what) {
        Ok(()) => Ok(()),
        Err(error)
            if is_stale_lockfile_conflict(&ui::strip_ansi(&ui::with_details(&error)))
                && workspace.join("Cargo.lock").is_file()
                && fs::remove_file(workspace.join("Cargo.lock")).is_ok() =>
        {
            ui::note(format!(
                "refreshed stale generated lockfile {}",
                ui::path(&workspace.join("Cargo.lock"))
            ));
            ui::cargo(cmd, what)
        }
        Err(error) => Err(error),
    }
}

/// The generated workspace's [`DESIGN_PROFILE`]: light optimization with no
/// debug info, built again on every change to the app's Rust code, so without
/// LTO and incremental, in its own `target/design`, apart from the `release`
/// builds that packages ship. Hot runtime crates stay at `opt-level = 3`.
pub(super) const DESIGN_PROFILE_TOML: &str = "
# A design tool's optimized runs (`nsh run --release` with NSH_DESIGN_SOCKET):
# the development host and the describing program, built together, and again
# on every change to the app's Rust code, so incremental and without LTO.
# Packages keep `release`.
[profile.design]
inherits = \"release\"
opt-level = 1
debug = false
lto = \"off\"
codegen-units = 16
incremental = true

[profile.design.package.quickjs-jit-sys]
opt-level = 3

[profile.design.package.taffy]
opt-level = 3

[profile.design.package.objc2]
opt-level = 3

[profile.design.package.objc2-encode]
opt-level = 3
";

/// The desktop a design tool starts the app on optimized: `nsh run
/// --release` or `nsh dev --release` with `NSH_DESIGN_SOCKET` set
/// (`docs/dev/design-mode.md`, [`is_design_release_run`]). Its development
/// host and the describing program then build together, in one `cargo
/// build` with [`DESIGN_PROFILE`], instead of a debug program and a release
/// host each on its own: Cargo unifies features within one invocation only,
/// so what the two share builds once, and an edit to the app's crates
/// rebuilds incrementally ([`RustApp::describe`], [`host_profile`]).
static DESIGN_HOST: std::sync::Mutex<Option<Platform>> = std::sync::Mutex::new(None);

/// Builds this command's describing program with the development host for
/// `platform`, both with [`DESIGN_PROFILE`] ([`DESIGN_HOST`]).
pub(crate) fn set_design_host(platform: Platform) {
    *DESIGN_HOST.lock().unwrap_or_else(|e| e.into_inner()) = Some(platform);
}

/// [`DESIGN_HOST`].
pub(super) fn design_host() -> Option<Platform> {
    *DESIGN_HOST.lock().unwrap_or_else(|e| e.into_inner())
}

/// The member of the main workspace that is the development host of
/// `platform`, for the platforms with a design mode: the desktops. GPUI's
/// and the terminal's hosts are workspaces of their own, which define no
/// [`DESIGN_PROFILE`].
pub(super) fn design_mode_host(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::MacOs => Some("macos-host"),
        Platform::Linux => Some("linux-host"),
        Platform::Windows => Some("windows-host"),
        Platform::IphoneOs
        | Platform::IphoneSimulator
        | Platform::MacCatalyst
        | Platform::Gpui
        | Platform::Tui => None,
    }
}

/// Whether a command is a design tool's optimized run ([`DESIGN_HOST`]):
/// `release` (`--release`) on `platform`, one with a design mode
/// ([`design_mode_host`]), with `socket` (`NSH_DESIGN_SOCKET`) set and not
/// empty.
pub(crate) fn is_design_release_run(
    release: bool,
    platform: Platform,
    socket: Option<&std::ffi::OsStr>,
) -> bool {
    release
        && design_mode_host(platform).is_some()
        && socket.is_some_and(|socket| !socket.is_empty())
}

/// The Cargo profile a build of a generated workspace uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Profile {
    /// Cargo's `dev`.
    Dev,
    /// Cargo's `release`.
    Release,
    /// The generated workspace's [`DESIGN_PROFILE`].
    Design,
    /// The generated workspace's [`RUNNER_PROFILE`].
    Runner,
    /// The generated workspace's [`DESCRIBE_PROFILE`].
    Describe,
}

impl Profile {
    /// The name `cargo build --profile` takes, for a profile other than
    /// `dev` and `release` (which [`Build::release`] chooses).
    pub(super) fn custom(self) -> Option<&'static str> {
        match self {
            Profile::Design => Some(DESIGN_PROFILE),
            Profile::Runner => Some(RUNNER_PROFILE),
            Profile::Describe => Some(DESCRIBE_PROFILE),
            Profile::Dev | Profile::Release => None,
        }
    }
}

/// The profile the development host (`runner` false) or release runner of
/// `platform` builds with. A release runner, which packages ship, always
/// takes [`RUNNER_PROFILE`]. A development host is `dev`, or optimized with `nsh run
/// --release` (`release_hosts`, [`RELEASE_HOSTS`]): [`DESIGN_PROFILE`] in a
/// design tool's run (`design`, [`DESIGN_HOST`]) on a platform with a design
/// mode ([`design_mode_host`]), else `release`.
pub(super) fn host_profile(
    platform: Platform,
    runner: bool,
    release_hosts: bool,
    design: bool,
) -> Profile {
    if runner {
        Profile::Runner
    } else if design && design_mode_host(platform).is_some() {
        Profile::Design
    } else if release_hosts || design {
        Profile::Release
    } else {
        Profile::Dev
    }
}

/// What `nsh package` names and versions the app (`--id`, `--name`,
/// `--version`, `--build`), so a Rust app's root reports the package's
/// identity (`nsh_core::element::app_info`), as a TSX app's `appInfo()`
/// does; `None`: not packaging, `nsh.json`'s.
pub(super) static PACKAGE: std::sync::Mutex<Option<PackageIdentity>> = std::sync::Mutex::new(None);

/// `nsh package`'s identity flags ([`PACKAGE`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct PackageIdentity {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) build: Option<u32>,
}

/// Makes this command a package of `identity` ([`PACKAGE`]), before the
/// workspace is written.
pub(crate) fn set_package_identity(identity: PackageIdentity) {
    *PACKAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(identity);
}

/// The platform crate features `nsh package` builds the release runner
/// with (`crate::native_features`); `None`: all of them.
pub(super) static RUNNER_FEATURES: std::sync::Mutex<Option<Vec<String>>> =
    std::sync::Mutex::new(None);

/// Builds this command's release runners with only `features` of their
/// platform crate ([`RUNNER_FEATURES`]).
pub(crate) fn set_runner_features(features: Vec<String>) {
    *RUNNER_FEATURES.lock().unwrap_or_else(|e| e.into_inner()) = Some(features);
}

/// The gates (`nsh_part_*`, `nsh_ui_set_*`, `nsh_ui_set_*__*`) that release
/// runners register (`crate::native_features::part_gates`). `None`: all of
/// them (development, design-host, test, describe, or unanalyzed builds).
pub(super) static RUNNER_PARTS: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Builds this command's release runners with only the parts whose gates are
/// in `gates` ([`RUNNER_PARTS`]): both `nsh/base` (`nsh_part_<name>`) and
/// split app / served UI sets (`nsh_ui_set_<spec>__<part>`). Unused parts are
/// never referenced in the generated runner so `rustc` + LTO strips them.
/// Design-host, development, test, and describe builds ignore this setting.
pub(crate) fn set_runner_parts(gates: &[String]) {
    *RUNNER_PARTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(gates.to_vec());
}

/// The active release-runner gates, or `None` when none were set or when
/// running as a design host (design hosts must never strip components).
pub(super) fn runner_gates() -> Option<Vec<String>> {
    if design_host().is_some() {
        return None;
    }
    RUNNER_PARTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// The Rust crate alias used in generated runner manifests for a split-capable
/// served UI set package (`Registry::split_parts`).
pub(crate) fn split_dep_ident(package: &str) -> String {
    format!("split_{}", package.replace('-', "_"))
}

/// The parts of `nsh/base` but the core, and the runner feature each needs
/// (`crates/nsh-macos-app/build.rs`).
pub(super) const BASE_PARTS: &[(&str, Option<&str>)] = &[
    ("menu", None),
    ("overlays", None),
    ("select", None),
    ("command", None),
    ("combobox", None),
    ("toast", None),
    ("pickers", None),
    ("color_picker", None),
    ("emoji_picker", Some("emoji-picker")),
    ("carousel", None),
    ("tree", None),
    ("fields", None),
    ("text_view", None),
    ("editor", Some("editor")),
    ("diff", Some("editor")),
    ("rich_editor", Some("rich-editor")),
    ("data_table", None),
    ("table", None),
    ("dock", None),
    ("resizable", None),
    ("plot", Some("plot")),
    ("term", Some("term")),
];

/// `nsh/base`'s set with its core and `parts` (names in `nsh_base::parts`),
/// for a release runner: `nsh_base::registry()` when `parts` has them all.
/// A part that needs a runner feature is there only when the runner has it.
pub(super) fn base_set_of(parts: &[String]) -> String {
    let has = |name: &str| parts.iter().any(|p| p == name);
    if BASE_PARTS.iter().all(|(name, _)| has(name)) {
        return "nsh_base::registry()".to_owned();
    }
    let picked: Vec<(&str, Option<&str>)> = BASE_PARTS
        .iter()
        .filter(|(name, _)| has(name))
        .copied()
        .collect();
    // A `#[cfg]` on an expression is not Rust: `#[cfg(..)] x as T` in an
    // array is E0658 on stable, and `cfg` is not supported in that position
    // on nightly either. A part that needs a runner feature is pushed in a
    // statement, where `cfg` is allowed; the others stay in the array.
    if picked.iter().any(|(_, feature)| feature.is_some()) {
        let mut set = String::from(
            "{ #[allow(unused_mut)] let mut parts = \
             vec![nsh_base::parts::core as nsh_base::parts::Part]; ",
        );
        for (name, feature) in picked {
            if let Some(feature) = feature {
                set.push_str(&format!("#[cfg(feature = {feature:?})] "));
            }
            set.push_str(&format!(
                "parts.push(nsh_base::parts::{name} as nsh_base::parts::Part); "
            ));
        }
        set.push_str("nsh_base::registry_of(parts) }");
        return set;
    }
    let mut set =
        String::from("nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part");
    for (name, _) in picked {
        set.push_str(&format!(
            ", nsh_base::parts::{name} as nsh_base::parts::Part"
        ));
    }
    set.push_str("])");
    set
}

/// The features a release runner's crate forwards to its runner library
/// (`nsh-windows-app`, ...) for the platform crate `platform`: the
/// library's defaults, so a build that names none of them is the whole
/// runner it always was.
pub(super) fn runner_features(platform: &str) -> &'static [&'static str] {
    const ALL: &[&str] = &[
        "js",
        "shader",
        "editor",
        "emoji-picker",
        "highlight",
        "math",
        "plot",
        "rich-editor",
        "term",
        "zlib",
        "crypto",
        "websocket",
        "updater",
        "svg",
    ];
    const LINUX: &[&str] = &[
        "js",
        "shader",
        "editor",
        "emoji-picker",
        "highlight",
        "math",
        "plot",
        "rich-editor",
        "term",
        "zlib",
        "crypto",
        "webview",
        "websocket",
        "updater",
        "svg",
        "net",
        "sound",
        "webp",
    ];
    const WINDOWS: &[&str] = &[
        "js",
        "shader",
        "editor",
        "emoji-picker",
        "highlight",
        "math",
        "plot",
        "rich-editor",
        "term",
        "zlib",
        "crypto",
        "webview",
        "websocket",
        "updater",
        "svg",
        "net",
        "media",
        "webp",
    ];
    match platform {
        "nsh-platform-linux" => LINUX,
        "nsh-platform-windows" => WINDOWS,
        _ => ALL,
    }
}

/// The cargo arguments of a release runner of `platform`: its features
/// when [`set_runner_features`] chose some, each the runner's crate has
/// (`net` is not macOS's, `sound` only Linux's, `media` only Windows',
/// `webp` only Linux's and Windows').
pub(super) fn runner_feature_args(platform: &str) -> Vec<String> {
    let Some(chosen) = RUNNER_FEATURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        return Vec::new();
    };
    let has = runner_features(platform);
    let kept: Vec<&str> = has
        .iter()
        .copied()
        .filter(|f| chosen.iter().any(|c| c == f))
        .collect();
    vec![
        "--no-default-features".into(),
        "--features".into(),
        kept.join(","),
    ]
}

/// Makes `app` the app of this command ([`current`]).
pub(crate) fn set_current(app: RustApp) {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(app);
}

/// Forgets the app of this command: a TSX app whose own runner could not
/// be built ([`runner_only`]) ships the prebuilt one instead.
pub(crate) fn clear_current() {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The app's own Rust code may make a web view: a source file under one
/// of its crates' directories spells `WebView` or `web_view`. Its runner
/// keeps `webview` then, as no bundle import tells about it (#2377).
pub(crate) fn may_make_web_view(app: &RustApp) -> bool {
    rust_code_use(app).web_view
}

/// What the app's own Rust code may use that no bundle import tells
/// about, by what a source file under one of its crates' directories
/// spells: a web view (`WebView`, `web_view`, anywhere in a name), a
/// shader or GPU view (a name [`makes_shader`]), the functions that make
/// the rest, `load_sound`,
/// `audio_player` and `video` (called, or named by a path), or
/// `prompt_for_update`. Its runner keeps their features then, and the
/// update prompt's window.
/// Those count only as whole names, not the types they return: `Sound`
/// and `Video` are common in other names (`Win32_SoundDevice`, an icon
/// set's `Icon::Video`).
pub(crate) fn rust_code_use(app: &RustApp) -> crate::native_features::RustCodeUse {
    fn read(dir: &Path, found: &mut crate::native_features::RustCodeUse) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name();
            if path.is_dir() {
                if name != "target" && !name.to_string_lossy().starts_with('.') {
                    read(&path, found);
                }
            } else if path.extension().is_some_and(|x| x == "rs")
                && let Ok(s) = std::fs::read_to_string(&path)
            {
                found.web_view |= s.contains("WebView") || s.contains("web_view");
                for (before, name, after) in names(&s) {
                    found.shader |= makes_shader(name);
                    let sound = name == "load_sound";
                    found.sound |= sound;
                    found.media |= sound
                        || name == "audio_player"
                        || name == "video"
                            && (before.ends_with("::") || after.trim_start().starts_with('('));
                    found.prompt_for_update |= name == "prompt_for_update";
                }
            }
        }
    }
    /// The names `code` spells, each with the code before and after it.
    fn names(code: &str) -> impl Iterator<Item = (&str, &str, &str)> {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let mut at = 0;
        std::iter::from_fn(move || {
            let start = at + code[at..].find(word)?;
            let end = code[start..]
                .find(|c| !word(c))
                .map_or(code.len(), |n| start + n);
            at = end;
            Some((&code[..start], &code[start..end], &code[end..]))
        })
    }
    let mut found = crate::native_features::RustCodeUse::default();
    for dir in &app.watched {
        read(dir, &mut found);
    }
    // Inspect the app's own listed crates' library source (excluding tests /
    // examples / benches) for direct `nsh_base::registry()` / `by_name(...)`
    // calls so release-runner part narrowing stays sound for mixed-Rust apps.
    fn read_part_use(dir: &Path, found: &mut crate::native_features::RustCodeUse) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name();
            if path.is_dir() {
                if !matches!(
                    name.to_str(),
                    Some("target" | "tests" | "examples" | "benches")
                ) && !name.to_string_lossy().starts_with('.')
                {
                    read_part_use(&path, found);
                }
            } else if path.extension().is_some_and(|x| x == "rs")
                && let Ok(s) = std::fs::read_to_string(&path)
            {
                scan_rust_part_use(&s, found);
            }
        }
    }
    for krate in app.crates.iter().filter(|c| c.is_listed()) {
        let src = krate.dir.join("src");
        if src.is_dir() {
            read_part_use(&src, &mut found);
        } else {
            read_part_use(&krate.dir, &mut found);
        }
    }
    found
}

/// Scans Rust source `code` for direct `nsh_base::registry()` / `nsh_base::set()`
/// calls and `by_name(...)` dynamic component lookups.
fn scan_rust_part_use(code: &str, found: &mut crate::native_features::RustCodeUse) {
    let bytes = code.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for (i, _) in code.char_indices() {
        // Direct `nsh_base::registry(` or `nsh_base::set(`.
        if (code[i..].starts_with("nsh_base::registry") || code[i..].starts_with("nsh_base::set"))
            && (i == 0 || !is_word(bytes[i - 1]))
        {
            let prefix_len = if code[i..].starts_with("nsh_base::registry") {
                "nsh_base::registry".len()
            } else {
                "nsh_base::set".len()
            };
            let after = &code[i + prefix_len..];
            if after.trim_start().starts_with('(') {
                found.all_base_parts = true;
            }
        }
        // `::by_name(...)` or `.by_name(...)`.
        if code[i..].starts_with("by_name")
            && i > 0
            && (code[..i].ends_with("::") || code[..i].ends_with('.'))
        {
            let after = code[i + "by_name".len()..].trim_start();
            if let Some(after_open) = after.strip_prefix('(') {
                let inner = after_open.trim_start();
                if let Some(lit_rest) = inner.strip_prefix('"')
                    && let Some(end_quote) = lit_rest.find('"')
                    && !lit_rest[..end_quote].contains('\\')
                    && lit_rest[end_quote + 1..]
                        .trim_start()
                        .starts_with([')', ','])
                {
                    let name = lit_rest[..end_quote].to_owned();
                    if !name.is_empty() && !found.by_name_components.contains(&name) {
                        found.by_name_components.push(name);
                    }
                } else {
                    found.dynamic_by_name = true;
                }
            }
        }
    }
}

/// The platform crate features a Rust app's own code may need, by the
/// names a source file under one of its crates' directories spells
/// ([`rust_code_use`]'s reading): a name that [`makes_shader`] keeps
/// `shader`;
/// `emojipicker` `emoji-picker`; `textview`, `markdown`, `math` or
/// `richeditor` `math` and `highlight`; `editor` or `diffview` `editor`
/// and `highlight`; `richeditor` `rich-editor`; `plot` or `chart` `plot`;
/// `terminal` `term`; `websocket` and `updater` theirs. A name kept by
/// mistake only keeps a feature; one missed leaves a component out of the
/// package, so the list errs on keeping.
pub(crate) fn rust_code_features(app: &RustApp) -> Vec<&'static str> {
    fn read(dir: &Path, found: &mut Vec<&'static str>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name();
            if path.is_dir() {
                if name != "target" && !name.to_string_lossy().starts_with('.') {
                    read(&path, found);
                }
            } else if path.extension().is_some_and(|x| x == "rs")
                && let Ok(s) = std::fs::read_to_string(&path)
            {
                for word in s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                    for feature in code_name_features(word) {
                        if !found.contains(feature) {
                            found.push(feature);
                        }
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    for dir in &app.watched {
        read(dir, &mut found);
    }
    found
}

/// Whether `word`, a name in a Rust app's code, may make a shader or GPU
/// view: without case and underscores it has `shader`, `gpuview`,
/// `screentransition` or `screeneffect` (`shader()`, `ShaderEffect`,
/// `gpu_view()`, `screen_transition`). The two readings of the app's code
/// ([`rust_code_use`], [`rust_code_features`]) keep `shader` by it alike.
pub(super) fn makes_shader(word: &str) -> bool {
    let word: String = word
        .chars()
        .filter(|c| *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    ["shader", "gpuview", "screentransition", "screeneffect"]
        .iter()
        .any(|part| word.contains(part))
}

/// The platform crate features a name in a Rust app's code may need
/// ([`rust_code_features`]).
pub(super) fn code_name_features(word: &str) -> &'static [&'static str] {
    let word: String = word
        .chars()
        .filter(|c| *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let has = |part: &str| word.contains(part);
    if has("richeditor") {
        &["rich-editor", "editor", "highlight", "math"]
    } else if has("textview") || has("markdown") || has("math") {
        &["highlight", "math"]
    } else if has("editor") || has("diffview") {
        &["editor", "highlight"]
    } else if makes_shader(&word) {
        &["shader"]
    } else if has("emojipicker") {
        &["emoji-picker"]
    } else if has("plot") || has("chart") {
        &["plot"]
    } else if has("terminal") {
        &["term"]
    } else if has("websocket") {
        &["websocket"]
    } else if has("updater")
        || has("updateprompt")
        || has("promptforupdate")
        || has("updatepresenter")
        || word == "packageversion"
    {
        &["updater"]
    } else {
        &[]
    }
}

/// The features a Rust app's `nsh.json` keeps (`"features"`), which its
/// package has whatever its code spells ([`rust_runner_features`]).
pub(super) static RUST_KEPT_FEATURES: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

/// Makes a Rust app's package keep `features` ([`RUST_KEPT_FEATURES`]).
pub(crate) fn set_rust_kept_features(features: Vec<String>) {
    *RUST_KEPT_FEATURES.lock().unwrap_or_else(|e| e.into_inner()) = features;
}

/// The cargo arguments that turn a Rust app's runner's (`rust-<platform>`)
/// platform crate features on, on top of those the app's crates name
/// (#3961): every feature [`rust_app_platform`] names for `nsh run`
/// (`release` false), so development has every component, and for a
/// package only those `code` says its Rust code may need
/// ([`rust_code_features`]; Linux's `sound` when it may load one,
/// [`rust_code_use`]) or `nsh.json` keeps ([`set_rust_kept_features`]), and
/// Linux's and Windows' `webp`, since an image's format comes from data and the crates
/// of an app written before the feature do not name it. An app whose crates name the platform crate with
/// only a few features (the `nsh init` template, [`rust_template_platform`])
/// thus packages only what it uses.
pub(super) fn rust_runner_features(
    platform: Platform,
    release: bool,
    code: impl FnOnce() -> (Vec<&'static str>, bool),
) -> Vec<String> {
    let krate = match platform {
        Platform::Linux => "nsh-platform-linux",
        Platform::MacOs => "nsh-platform-macos",
        Platform::Windows => "nsh-platform-windows",
        Platform::IphoneOs | Platform::IphoneSimulator | Platform::MacCatalyst => {
            "nsh-platform-ios"
        }
        Platform::Tui | Platform::Gpui => return Vec::new(),
    };
    let all = rust_app_platform_features(krate);
    let kept: Vec<&str> = if release {
        let (used, sound) = code();
        let kept = RUST_KEPT_FEATURES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        all.into_iter()
            .filter(|f| {
                used.contains(f)
                    || *f == "sound" && sound
                    || *f == "webp"
                    || kept.iter().any(|k| k == f)
            })
            .collect()
    } else {
        all
    };
    if kept.is_empty() {
        return Vec::new();
    }
    let list: Vec<String> = kept.iter().map(|f| format!("{krate}/{f}")).collect();
    vec!["--features".into(), list.join(",")]
}

/// The optional features of `nsh-platform-web` that a Rust app's web runtime
/// (`rust-web`) turns on only when the app needs them.
pub(super) const WEB_RUST_FEATURES: &[&str] = &[
    "shader",
    "editor",
    "emoji-picker",
    "highlight",
    "math",
    "plot",
    "rich-editor",
    "term",
];

/// The `nsh-platform-web/<feature>` entries a Rust app's web runtime
/// (`rust-web`) passes to Cargo, on top of whatever features the app's own
/// crates turn on: those `code` says the app's Rust code may need
/// ([`rust_code_features`]) and those `nsh.json` `"features"` keeps
/// ([`set_rust_kept_features`]).
///
/// Unlike the native `nsh run` runners (which turn every optional feature on in
/// development), web builds stay trimmed in development too so a Rust web app
/// that does not use shaders or optional `nsh-base` parts avoids compiling
/// naga, syntect, and `math`'s C `zstd` library on wasm32.
pub(super) fn rust_web_features(code: impl FnOnce() -> Vec<&'static str>) -> Vec<String> {
    let used = code();
    let kept = RUST_KEPT_FEATURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    WEB_RUST_FEATURES
        .iter()
        .copied()
        .filter(|f| used.contains(f) || kept.iter().any(|k| k == f))
        .map(|f| format!("nsh-platform-web/{f}"))
        .collect()
}

/// The cargo arguments that turn web views on in a Rust app's runner
/// (`rust-<platform>`) on Linux and Windows, the platform crates whose
/// `webview` is a feature (#2706). A package keeps it when
/// [`set_runner_features`] chose it; `nsh run`, which chooses nothing, when
/// the app's code may make a web view ([`may_make_web_view`]), as a package
/// would, so the development runner does not show a placeholder where the
/// released one shows the page.
pub(super) fn rust_runner_web_view(
    platform: Platform,
    may: impl FnOnce() -> bool,
) -> Vec<&'static str> {
    let feature = match platform {
        Platform::Linux => "nsh-platform-linux/webview",
        Platform::Windows => "nsh-platform-windows/webview",
        _ => return Vec::new(),
    };
    let chosen = RUNNER_FEATURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|chosen| chosen.iter().any(|f| f == "webview"));
    if chosen.unwrap_or_else(may) {
        vec!["--features", feature]
    } else {
        Vec::new()
    }
}

/// Whether `nsh run`'s bundle may make a web view, as its development
/// session last built it ([`set_dev_bundle_web_view`]); `None` when no
/// session built it (`nsh test`, a failed build).
pub(super) static DEV_BUNDLE_WEB_VIEW: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

/// A Linux development host was built without web views
/// ([`dev_host_web_view`]).
pub(super) static DEV_HOST_WITHOUT_WEB_VIEW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Records whether the bundle a development session built may make a web
/// view (it spells `webview`, or `nsh.json` keeps the feature). A bundle
/// that makes one after the host was built without them says so once: the
/// host shows a placeholder until `nsh run` starts again.
pub(crate) fn set_dev_bundle_web_view(may: bool) {
    let mut last = DEV_BUNDLE_WEB_VIEW
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if may
        && last.replace(true) == Some(false)
        && DEV_HOST_WITHOUT_WEB_VIEW.swap(false, std::sync::atomic::Ordering::Relaxed)
    {
        crate::ui::warn(
            "the app now makes a WebView, which this development host was built without: \
             it shows a placeholder until `nsh run` starts again",
        );
    } else if !may {
        *last = Some(false);
    }
}

/// The cargo arguments that turn web views on in a Rust app's Linux
/// development host: only when the app may make one, by its bundle
/// ([`set_dev_bundle_web_view`]; not known: kept) or its own Rust code
/// (`may`), as its package would (#2377), and this machine can build them
/// (`can`, [`crate::runtime::linux_web_views`]). An app that makes none
/// builds no WebKitGTK.
pub(super) fn dev_host_web_view(
    may: impl FnOnce() -> bool,
    can: impl FnOnce() -> bool,
) -> Vec<&'static str> {
    let bundle = *DEV_BUNDLE_WEB_VIEW
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let wanted = bundle.unwrap_or(true) || may();
    if wanted && can() {
        DEV_HOST_WITHOUT_WEB_VIEW.store(false, std::sync::atomic::Ordering::Relaxed);
        vec!["--features", "nsh-platform-linux/webview"]
    } else {
        DEV_HOST_WITHOUT_WEB_VIEW.store(!wanted, std::sync::atomic::Ordering::Relaxed);
        Vec::new()
    }
}
