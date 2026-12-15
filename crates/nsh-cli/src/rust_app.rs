//! Apps with Rust components of their own: `"rust": "<crate dir>"` in
//! `nsh.json` (or a list of them, [`crates`]) names library crates, each
//! with a `#[native_module("<specifier>")]` function at its root, which
//! registers its components and modules into a UI set the app imports by
//! that specifier. The attribute makes the entry the generated code calls
//! ([`ENTRY`]); each crate is linked under a name of its own
//! ([`AppCrate::name`]), so their entries do not clash. The nshm the app
//! installs (`"dependencies"`) and those its crates depend on through Cargo
//! ([`cargo_nshm`]) are linked the same way, after them.
//!
//! The prebuilt `nsh` does not link such components, and never needs to:
//! the toolchain reads a UI set as data (nsh-core `ui::description`). `nsh`
//! writes a Cargo workspace in `.nsh/rust` ([`RustApp::write_workspace`])
//! with:
//!
//! - `describe`, a program of nsh-core and the app's crates only, which
//!   calls each crate's entry and prints the sets' description: their
//!   exports and kinds, TypeScript declarations, re-exports and files.
//!   `nsh` builds and runs it before every command on the app
//!   ([`RustApp::describe`]; Cargo says whether the crates changed, the
//!   output is kept in `.nsh/rust/description.json` until they do), then
//!   bundles, compiles bytecode, writes `.nsh/types`, serves and packages
//!   the app itself;
//! - the iOS, macOS, Linux, Windows and GPUI development hosts and release
//!   runners, the Android library and the web runtime (a WebAssembly
//!   module, [`RustApp::web`]), each linking the app's crates: `nsh` builds
//!   the ones a command needs ([`RustApp::runtime`], [`RustApp::android`])
//!   instead of taking the prebuilt ones;
//! - `test`, the headless runner of `nsh test` (`nsh_testing::runner`):
//!   engines with the app's crates, which run the test files and the apps
//!   they open (for a Rust app, its root) with the bytecode `nsh` compiles
//!   for it ([`RustApp::test_runner`]);
//! - for a Rust app (`nsh.json` `"root"`), its runners without a JS
//!   runtime: `rust-<platform>`, with no QuickJS, so such an app never
//!   builds the JS engine, the bundler or the CLI to run.
//!
//! During `nsh dev` / `nsh run` a change to the app's Rust code ends the
//! session ([`Restart`]); the command describes the app again, builds what
//! it runs anew and starts again in the same process (a build that fails
//! then waits for the next change: [`RustApp::wait_after`]).
//!
//! The workspace takes nsh's crates where the app's crates do
//! ([`Nsh::of`]): from crates.io at this `nsh`'s version ([`VERSION`]: the
//! generated code calls their API), or from the checkout they depend on by
//! path or Git, with the app's crates.io and Git dependencies on nsh patched
//! to that checkout. A direct Git pin Cargo resolves to a checkout must name
//! this `nsh`'s own revision (or, when either revision is unknown, its
//! version): a mismatch stops the command before it writes a workspace,
//! instead of silently rewriting the app's manifests. A crate that takes nsh
//! through another crate (a framework that re-exports it) counts with the
//! `nsh-core` it resolves. A crates.io requirement (an nshm's among them)
//! that the version the workspace takes nsh at does not satisfy, this
//! `nsh`'s or the checkout's, is rewritten to it ([`write_retargeted`]): a
//! patch would not replace it, and Cargo would build a second `nsh-core`
//! from crates.io. It builds in the app's own `target`, as a Cargo project
//! in the app's directory would, or in `CARGO_TARGET_DIR`.

use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, bail};
use nsh_core::element::description::{Description, PartDescription, SetDescription};
use sha2::{Digest as _, Sha256};

use crate::{
    apple::{AppleMinimums, ApplePlatform},
    runtime::Platform,
    ui,
    web::SetSplit,
};

// nshx only: a release of the fork takes the fork's crates at its tag.
mod nshx_tag;

/// The function `#[native_module]` makes at the root of the app's crate
/// (`nsh-macros` `native_module.rs`): the crate's UI set.
const ENTRY: &str = "__nsh_native_module";
/// The prefix of the hidden function `#[native_module]` makes at the
/// crate's root for each part of its set (nsh-macros `native_module.rs`).
const PART: &str = "__nsh_native_part_";
/// The hidden function `#[native_module]` makes at the crate's root: the
/// parts of its set, which the describe program makes the set of and
/// compares with the set (nsh-macros `native_module.rs`).
const SPLIT: &str = "__nsh_native_module_split";

/// The prefix of the function `#[native_components(<platform>)]` makes at
/// the root of the app's crate (`nsh-macros` `native_components.rs`): the
/// native components it registers on that platform.
const COMPONENTS_ENTRY: &str = "__nsh_native_components_";

/// The app of this command, if it has Rust crates ([`set_current`]).
static CURRENT: std::sync::Mutex<Option<RustApp>> = std::sync::Mutex::new(None);

/// Set once a development session started again after a change to the
/// app's Rust code: a failed build then waits for the next change instead
/// of ending the session ([`RustApp::build_with`]).
static RESTARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set while [`RustApp::prebuild`] builds: a failing build reports its
/// error instead of waiting for the next change.
static PREBUILDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The hosts this command built ([`RustApp::runtime`]): the ones
/// [`RustApp::prebuild`] builds anew while the session still runs.
static RUNTIMES: std::sync::Mutex<Vec<(crate::runtime::Platform, bool, Option<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// Set by `nsh run --release`: the development host is an optimized
/// (`--release`) build too, so what the session shows runs at the speed
/// the app ships at ([`RustApp::host`]).
static RELEASE_HOSTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Builds this command's development hosts optimized ([`RELEASE_HOSTS`]).
pub(crate) fn set_release_hosts() {
    RELEASE_HOSTS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The profile the generated workspace defines for a design tool's
/// optimized runs ([`DESIGN_HOST`], [`DESIGN_PROFILE_TOML`]).
const DESIGN_PROFILE: &str = "design";

/// Opt-in env var (`NSH_DESIGN_DYLIB=1`, default OFF) that prototypes a local
/// Rust `dylib` wrapper crate (`design-dylib`) for desktop development hosts so
/// incremental app re-links dynamically link NSH's runtime crates instead of
/// statically re-linking them. Strictly experimental (Windows PE/COFF caps DLL
/// exports at 65,535 symbols).
const DESIGN_DYLIB_ENV: &str = "NSH_DESIGN_DYLIB";

fn parse_design_dylib_flag(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

fn design_dylib_enabled() -> bool {
    parse_design_dylib_flag(env::var(DESIGN_DYLIB_ENV).ok().as_deref())
}

/// Whether linker stderr indicates the Windows PE/COFF 65,535 DLL symbol-export
/// limit (MSVC `LNK1189` or `lld-link` export ordinal overflow).
fn is_windows_symbol_limit_error(stderr: &str) -> bool {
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
fn is_stale_lockfile_conflict(stderr: &str) -> bool {
    stderr.contains("failed to select a version for")
        && stderr.contains("all possible versions conflict with previously selected packages")
        && stderr.contains("(locked to ")
}

/// Runs `cmd` against the generated workspace `workspace`. If Cargo fails due
/// to a stale generated `Cargo.lock` conflict, removes that generated lockfile
/// and retries once so Cargo re-resolves cleanly.
fn run_workspace_cargo(workspace: &Path, cmd: &mut Command, what: &str) -> anyhow::Result<()> {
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
const DESIGN_PROFILE_TOML: &str = "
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
fn design_host() -> Option<Platform> {
    *DESIGN_HOST.lock().unwrap_or_else(|e| e.into_inner())
}

/// The member of the main workspace that is the development host of
/// `platform`, for the platforms with a design mode: the desktops. GPUI's
/// and the terminal's hosts are workspaces of their own, which define no
/// [`DESIGN_PROFILE`].
fn design_mode_host(platform: Platform) -> Option<&'static str> {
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
enum Profile {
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
    fn custom(self) -> Option<&'static str> {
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
fn host_profile(platform: Platform, runner: bool, release_hosts: bool, design: bool) -> Profile {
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
static PACKAGE: std::sync::Mutex<Option<PackageIdentity>> = std::sync::Mutex::new(None);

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
static RUNNER_FEATURES: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Builds this command's release runners with only `features` of their
/// platform crate ([`RUNNER_FEATURES`]).
pub(crate) fn set_runner_features(features: Vec<String>) {
    *RUNNER_FEATURES.lock().unwrap_or_else(|e| e.into_inner()) = Some(features);
}

/// The gates (`nsh_part_*`, `nsh_ui_set_*`, `nsh_ui_set_*__*`) that release
/// runners register (`crate::native_features::part_gates`). `None`: all of
/// them (development, design-host, test, describe, or unanalyzed builds).
static RUNNER_PARTS: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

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
fn runner_gates() -> Option<Vec<String>> {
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
const BASE_PARTS: &[(&str, Option<&str>)] = &[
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
fn base_set_of(parts: &[String]) -> String {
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
fn runner_features(platform: &str) -> &'static [&'static str] {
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
fn runner_feature_args(platform: &str) -> Vec<String> {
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
/// spells: a web view (`WebView`, `web_view`, anywhere in a name), a GPU
/// view (`gpu_view`), or the functions that make the rest, `load_sound`,
/// `audio_player` and `video` (called, or named by a path). Its runner
/// keeps their features then.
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
                found.gpu_view |= s.contains("gpu_view");
                for (before, name, after) in names(&s) {
                    let sound = name == "load_sound";
                    found.sound |= sound;
                    found.media |= sound
                        || name == "audio_player"
                        || name == "video"
                            && (before.ends_with("::") || after.trim_start().starts_with('('));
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
/// ([`rust_code_use`]'s reading): a name that, without case and
/// underscores, has `shader`, `screentransition` or `screeneffect` (or
/// is `gpuview`) keeps `shader`;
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

/// The platform crate features a name in a Rust app's code may need
/// ([`rust_code_features`]).
fn code_name_features(word: &str) -> &'static [&'static str] {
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
    } else if has("shader") || word == "gpuview" || has("screentransition") || has("screeneffect") {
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
static RUST_KEPT_FEATURES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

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
fn rust_runner_features(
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

/// The cargo arguments that turn web views on in a Rust app's runner
/// (`rust-<platform>`) on Linux and Windows, the platform crates whose
/// `webview` is a feature (#2706). A package keeps it when
/// [`set_runner_features`] chose it; `nsh run`, which chooses nothing, when
/// the app's code may make a web view ([`may_make_web_view`]), as a package
/// would, so the development runner does not show a placeholder where the
/// released one shows the page.
fn rust_runner_web_view(platform: Platform, may: impl FnOnce() -> bool) -> Vec<&'static str> {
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
static DEV_BUNDLE_WEB_VIEW: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

/// A Linux development host was built without web views
/// ([`dev_host_web_view`]).
static DEV_HOST_WITHOUT_WEB_VIEW: std::sync::atomic::AtomicBool =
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
fn dev_host_web_view(may: impl FnOnce() -> bool, can: impl FnOnce() -> bool) -> Vec<&'static str> {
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

impl RustApp {
    /// The generated workspace (`<app>/.nsh/rust`).
    pub(crate) fn workspace(&self) -> &Path {
        &self.workspace
    }
}

/// The app of this command, if it has Rust crates of its own.
pub(crate) fn current() -> Option<RustApp> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Records that the development session starts again after a change
/// ([`RESTARTED`]).
pub(crate) fn set_restarted() {
    RESTARTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The error a development session ends with when the app's Rust code
/// changed: the command starts again (`lib.rs` `run`).
#[derive(Debug)]
pub(crate) struct Restart;

impl std::fmt::Display for Restart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the app's Rust code changed")
    }
}

impl std::error::Error for Restart {}

/// An app with Rust crates of its own.
#[derive(Debug, Clone)]
pub(crate) struct RustApp {
    /// The generated workspace (`<app>/.nsh/rust`).
    workspace: PathBuf,
    /// Where nsh's crates come from.
    nsh: Nsh,
    /// The crates `nsh.json` `"rust"` lists, in its order, then its nshm
    /// (`"dependencies"`), then those the crates depend on through Cargo
    /// ([`cargo_nshm`]): each is a UI set of its own, after nsh's.
    crates: Vec<AppCrate>,
    /// The directories of the app's Rust code: the crates' and those of the
    /// local crates they depend on by path ([`path_dependencies`]), watched
    /// in development.
    watched: Vec<PathBuf>,
    /// The directories `nsh.json`'s `"watch"` skips (`WatchConfig`):
    /// events inside them are not the app's.
    watch_ignored: Vec<PathBuf>,
    /// A Rust app (`nsh.json` `"root"`, the entry is `nsh.json`): what its
    /// runners mount, with no JS.
    root: Option<RootConfig>,
    /// Its crates ask for another version of nsh: they build from manifests
    /// in the workspace ([`write_retargeted`]), its own left as they are.
    retargeted: bool,
    /// The command builds programs for this machine besides the describing
    /// one (the headless runner, a host or runner of its desktop): they
    /// share one build of what they have in common
    /// ([`RustApp::unify_features`]).
    unify: bool,
    /// The app's Rust nshm (`nsh add`): how each is patched (its Git URL,
    /// crate name or directory: `nshm::patch_table`), its package and its
    /// installed copy in `~/.nsh/nshms`. Whatever names them (the app's
    /// crates, other nshm) the workspace patches to those copies, so all
    /// link one.
    modules: Vec<(String, String, PathBuf)>,
    /// The oldest Apple systems its packages declare, which its builds for
    /// them compile for ([`set_deployment_target`]).
    minimums: AppleMinimums,
    /// Inputs from `nsh.json` for embedding simulated entitlements
    /// (`__TEXT,__entitlements`) when linking iOS Simulator binaries.
    ios_simulator: IosSimulatorConfig,
    /// Its Rust is nshm installed in `~/.nsh/nshms` only, which never
    /// change: its workspace is one every app with the same nshm shares
    /// ([`shared_workspace`]), built once, optimized throughout.
    shared: bool,
}

/// Inputs from `nsh.json` used to build simulated entitlements
/// (`simulator.xcent`) for iOS Simulator binaries (`ios-host`, `ios-app`,
/// `rust-ios`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct IosSimulatorConfig {
    /// The app's bundle identifier for `ios-app` and `rust-ios` (from
    /// `nsh.json` `"id"` or derived from the app's name/directory; overridden
    /// by `nsh package --id`). `ios-host` always uses [`crate::run::BUNDLE_ID`].
    app_id: String,
    /// `nsh.json` `ios.entitlements`.
    entitlements: serde_json::Map<String, serde_json::Value>,
    /// `nsh.json` `links`, whose web hosts become `applinks:<host>` in
    /// `com.apple.developer.associated-domains` for packaged simulator apps.
    links: Option<serde_json::Value>,
}

impl IosSimulatorConfig {
    /// Reads the app's simulator entitlement inputs from `nsh.json` (`config`),
    /// deriving `app_id` from `entry` when `"id"` is omitted.
    fn of(entry: &Path, config: Option<&serde_json::Value>) -> Self {
        let mut minimal = crate::package::AppConfig::default();
        minimal.id = config
            .and_then(|c| c.get("id"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        minimal.name = config
            .and_then(|c| c.get("name"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let app_id = crate::package::name_and_id(entry, &minimal).1;
        let entitlements = config
            .and_then(|c| c.get("ios"))
            .and_then(|ios| ios.get("entitlements"))
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        let links = config.and_then(|c| c.get("links")).cloned();
        Self {
            app_id,
            entitlements,
            links,
        }
    }
}

/// A crate of the app (`nsh.json` `"rust"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppCrate {
    /// Its package name (`gallery-native`).
    package: String,
    /// Its directory.
    dir: PathBuf,
    /// The Cargo features the app turns on (an nshm's `"features"` in
    /// `nsh.json`): the modules of it the app uses.
    features: Vec<String>,
    /// How the app links it.
    link: Link,
}

/// How the app links one of its crates.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Link {
    /// `nsh.json` lists it, in `"rust"` or `"dependencies"`.
    Listed,
    /// An nshm one of the app's crates depends on through Cargo
    /// ([`cargo_nshm`]). Its features are the ones those crates turn on,
    /// so the generated crates ask for none, its defaults included. It is
    /// in a directory (`None`), or where `source`, the keys of its
    /// dependency line (`version = "0.6.1"`, `git = "…", branch = "main"`),
    /// says: the copy Cargo gives the app's crates, which the generated
    /// crates then share.
    Cargo(Option<String>),
    /// One of nsh's own nshm ([`OWN_NSHM`]) that nsh's version of it
    /// stands for: linked from where the workspace takes nsh's crates, with
    /// the keys of [`Nsh::keys`], so it shares their `nsh-core`. The crate's
    /// `dir` is a copy to read it from.
    Nsh(String),
}

impl AppCrate {
    /// The crate `package` in `dir`.
    pub(crate) fn new(package: String, dir: PathBuf) -> AppCrate {
        AppCrate {
            package,
            dir,
            features: Vec::new(),
            link: Link::Listed,
        }
    }

    /// The same crate with `features` on.
    pub(crate) fn with_features(mut self, features: Vec<String>) -> AppCrate {
        self.features = features;
        self
    }

    /// The same crate, one of nsh's own nshm ([`OWN_NSHM`]), linked from
    /// where `nsh` takes nsh's crates ([`Link::Nsh`]).
    pub(crate) fn linked_with(mut self, nsh: &Nsh) -> AppCrate {
        self.link = Link::Nsh(nsh.keys(&self.package));
        self
    }

    /// Whether the app links it from where `nsh.json` lists it, rather than
    /// as one of the app's crates depends on it through Cargo
    /// ([`cargo_nshm`]) or as nsh's own ([`Link::Nsh`]).
    pub(crate) fn is_listed(&self) -> bool {
        self.link == Link::Listed
    }

    /// Whether Cargo takes it from a registry or Git rather than a
    /// directory, or it is nsh's own: none of the app's code to watch or
    /// debug.
    fn is_fetched(&self) -> bool {
        matches!(self.link, Link::Cargo(Some(_)) | Link::Nsh(_))
    }

    /// Whether it is one of nsh's own nshm ([`Link::Nsh`]).
    pub(crate) fn is_nsh(&self) -> bool {
        matches!(self.link, Link::Nsh(_))
    }

    /// What links it, for the comments of the generated code.
    fn origin(&self) -> &'static str {
        match self.link {
            Link::Listed => "nsh.json \"rust\"",
            Link::Cargo(_) => "a Cargo dependency of the app's crates",
            Link::Nsh(_) => "nsh.json \"dependencies\", from nsh",
        }
    }

    /// Its package name.
    pub(crate) fn package(&self) -> &str {
        &self.package
    }

    /// Its directory.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The Cargo features the app turns on.
    pub(crate) fn features(&self) -> &[String] {
        &self.features
    }

    /// `cargo <subcommand>` for this crate, run in its directory: its own
    /// workspace and target directory, as `cargo` there would use.
    pub(crate) fn cargo(&self, subcommand: &str) -> Command {
        let mut cmd = Command::new(cargo());
        cmd.arg(subcommand)
            .arg("--manifest-path")
            .arg(self.dir.join("Cargo.toml"))
            .current_dir(&self.dir);
        cmd
    }

    /// Whether the crate ships an SVG file under its `assets/` directory,
    /// which its `assets!()` builds only with nsh-core's `svg` feature.
    pub(crate) fn ships_svgs(&self) -> bool {
        fn ships(dir: &Path) -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return false;
            };
            entries.filter_map(Result::ok).any(|entry| {
                let path = entry.path();
                path.is_dir() && ships(&path)
                    || path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
            })
        }
        ships(&self.dir.join("assets"))
    }

    /// Whether the crate's manifest depends on `nsh-core` directly (not as
    /// a dev-dependency), so `--features nsh-core/svg` names a dependency
    /// of its.
    pub(crate) fn declares_nsh_core(&self) -> bool {
        nsh_dependencies(self).is_ok_and(|deps| {
            deps.iter()
                .any(|dep| dep["name"].as_str() == Some("nsh-core"))
        })
    }

    /// The name the generated code links it by (`app_gallery_native`):
    /// one per crate, so each crate's entry is found in its own.
    fn name(&self) -> String {
        format!("app_{}", self.package.replace('-', "_"))
    }

    /// Its line in the `[dependencies]` of a generated crate.
    fn dependency(&self) -> String {
        self.dependency_at(&self.dir)
    }

    /// Its line in the `[dependencies]` of a generated crate, built from
    /// the manifest in `dir`.
    fn dependency_at(&self, dir: &Path) -> String {
        match &self.link {
            Link::Listed => format!(
                "{} = {{ package = {:?}, path = {:?}{} }}",
                self.name(),
                self.package,
                dir.to_string_lossy(),
                features_value(&self.features)
            ),
            Link::Cargo(source) => {
                let source = source
                    .clone()
                    .unwrap_or_else(|| format!("path = {:?}", dir.to_string_lossy()));
                format!(
                    "{} = {{ package = {:?}, {source}, default-features = false }}",
                    self.name(),
                    self.package,
                )
            }
            Link::Nsh(source) => format!(
                "{} = {{ package = {:?}, {source}{} }}",
                self.name(),
                self.package,
                features_value(&self.features)
            ),
        }
    }
}

/// `, features = [...]` for a dependency's line, or nothing.
pub(crate) fn features_value(features: &[String]) -> String {
    if features.is_empty() {
        return String::new();
    }
    let list: Vec<String> = features.iter().map(|f| format!("{f:?}")).collect();
    format!(", features = [{}]", list.join(", "))
}

/// Where the generated workspace takes nsh's crates from: where the app's
/// crates take them from ([`Nsh::of`]), so the app and its hosts share one
/// core (or their component and registry types differ).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Nsh {
    /// crates.io, at this `nsh`'s version ([`VERSION`]): the app's crates
    /// ask for it (`nsh-core = "0.1.1"`, what `nsh init --template rust` writes).
    Registry,
    /// [`NSH_REPOSITORY`] at the installed nightly's own commit: an app
    /// with no crates of its own builds with the nsh that runs it.
    Nightly(&'static str),
    /// The checkout the app's crates depend on by path (`nsh init
    /// --template rust --nsh-source <dir>`): nsh's own examples, or an app
    /// trying changes to nsh.
    Source(PathBuf),
    /// The Git checkout Cargo resolved for the app, its repository URL and
    /// the locked revision.
    Git {
        checkout: PathBuf,
        url: String,
        rev: Option<String>,
    },
}

/// The version of nsh's crates an app builds with: this command line's, as
/// the code it generates calls their API.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// nsh's repository, where a nightly's crates come from.
pub(crate) const NSH_REPOSITORY: &str = "https://github.com/longbridge/nsh";

impl Nsh {
    /// The nsh this command line is: the checkout it was built in, the
    /// nightly's commit, or the release on crates.io.
    pub(crate) fn installed() -> anyhow::Result<Self> {
        Self::for_runner(
            crate::runtime::cli_checkout(),
            env!("NSH_CHANNEL"),
            env!("NSH_GIT_SHA_FULL"),
        )
    }

    /// Where an app whose own crates are `crates` takes nsh's crates from:
    /// where those crates do ([`Nsh::of`]), or, with none (a TSX app's
    /// runner, an app whose Rust is nshm only), this command line's
    /// ([`Nsh::installed`]), whose runtime runs the app.
    pub(crate) fn for_app(crates: &[AppCrate]) -> anyhow::Result<Self> {
        if crates.is_empty() {
            Self::installed()
        } else {
            Self::of(crates)
        }
    }

    /// The source of a runner generated for an app with no Rust crates.
    fn for_runner(
        checkout: Option<PathBuf>,
        channel: &str,
        revision: &'static str,
    ) -> anyhow::Result<Self> {
        match (checkout, channel, revision) {
            (Some(dir), _, _) => Ok(Self::Source(dir)),
            (None, "nightly", "unknown") => bail!("this nightly has no source revision"),
            (None, "nightly", rev) => Ok(Self::Nightly(rev)),
            _ => Ok(Self::Registry),
        }
    }

    /// Where the app's `crates` take nsh's crates from, as their
    /// dependencies say (`cargo metadata --no-deps`): from crates.io, or by
    /// path from one checkout, whatever its version. A direct Git dependency
    /// Cargo resolves to a checkout uses that checkout, and its locked
    /// revision must be this `nsh`'s: a different one stops the command,
    /// naming both, instead of being retargeted ([`Nsh::resolve`] is the
    /// resolution alone, for tests that use fixture checkouts). A crate that
    /// declares no nsh crate but takes nsh through another crate counts with
    /// the `nsh-core` it resolves. Mixed sources stop the command before a
    /// build fails on two `nsh-core`s.
    fn of(crates: &[AppCrate]) -> anyhow::Result<Nsh> {
        Self::of_with(crates, env!("NSH_GIT_SHA_FULL"))
    }

    /// [`Nsh::of`] with the revision this `nsh` was built from, for tests.
    fn of_with(crates: &[AppCrate], built: &str) -> anyhow::Result<Nsh> {
        let nsh = Self::resolve(crates)?;
        if let Nsh::Git { checkout, rev, .. } = &nsh {
            check_checkout(checkout, rev.as_deref(), built)?;
        }
        Ok(nsh)
    }

    /// The source the app's crates take nsh from, without checking that this
    /// binary is that source: tests resolve fixture Git checkouts.
    fn resolve(crates: &[AppCrate]) -> anyhow::Result<Nsh> {
        // The first dependency on nsh seen, and what it is (for errors).
        let mut first: Option<(Nsh, String)> = None;
        for c in crates {
            for dep in nsh_dependencies(c)? {
                let name = dep["name"].as_str().unwrap_or_default();
                let req = dep["req"].as_str().unwrap_or("*");
                let through = dep["through"]
                    .as_str()
                    .map(|t| format!(" through {t}"))
                    .unwrap_or_default();
                let (nsh, what) = match dep["path"].as_str() {
                    Some(path) => {
                        let checkout = checkout_of(Path::new(path)).with_context(|| {
                            format!(
                                "{} depends on {name} at {path}, which is in no nsh checkout",
                                c.package
                            )
                        })?;
                        let what = format!(
                            "{} takes {name}{through} from {}",
                            c.package,
                            checkout.display()
                        );
                        let nsh = match dep["git"].as_str() {
                            Some(url) => Nsh::Git {
                                checkout,
                                url: url.into(),
                                rev: dep["rev"].as_str().map(str::to_owned),
                            },
                            None => Nsh::Source(checkout),
                        };
                        (nsh, what)
                    }
                    None => (
                        Nsh::Registry,
                        format!("{} takes {name} {req}{through} from crates.io", c.package),
                    ),
                };
                match &first {
                    None => first = Some((nsh, what)),
                    Some((seen, seen_what)) if *seen != nsh => bail!(
                        "{what}, but {seen_what}: the app's crates take nsh's crates from one place"
                    ),
                    Some(_) => {}
                }
            }
        }
        Ok(first.map_or(Nsh::Registry, |(nsh, _)| nsh))
    }

    /// The checkout, if it is one.
    fn source(&self) -> Option<&Path> {
        match self {
            Nsh::Registry | Nsh::Nightly(_) => None,
            Nsh::Source(dir) | Nsh::Git { checkout: dir, .. } => Some(dir),
        }
    }

    /// The directory of nsh's crate `name` in the checkout, if it is one.
    pub(crate) fn crate_dir(&self, name: &str) -> Option<PathBuf> {
        self.source().map(|dir| nsh_crate(dir, name))
    }

    /// The dependency on nsh's crate `name` for a generated manifest, with
    /// `extra` keys (`, default-features = false`): `{ version = "=0.1.1" }`
    /// or `{ path = "…" }`.
    fn dep(&self, name: &str, extra: &str) -> String {
        format!("{{ {}{extra} }}", self.keys(name))
    }

    /// The keys of a dependency line that take nsh's crate `name` from
    /// here: `version = "=0.1.1"`, `git = "…", rev = "…"` or `path = "…"`.
    fn keys(&self, name: &str) -> String {
        match self {
            Nsh::Registry => format!("version = \"={VERSION}\""),
            Nsh::Nightly(rev) => format!("git = {NSH_REPOSITORY:?}, rev = {rev:?}"),
            Nsh::Source(dir) | Nsh::Git { checkout: dir, .. } => {
                format!("path = {:?}", nsh_crate(dir, name).to_string_lossy())
            }
        }
    }
}

/// Uses the hack, for Cargo's `unused_dependencies`.
const HACK_USE: &str =
    "\n// The features the app's programs share (`.nsh/rust/hack`).\nuse workspace_hack as _;\n";
/// What `<ws>/hack`'s dependencies were worked out from
/// ([`RustApp::write_hack`]).
const HACK_KEY: &str = "hack/.key";
const HACK_LIB_RS: &str = "//! Only dependencies: the features the app's programs share (nsh's\n//! `RustApp::unify_features`).\n";

/// What `hack/.key` holds: `key` and the digest of the manifest it was
/// worked out for.
fn hack_key_line(key: &str, manifest: &[u8]) -> String {
    format!("{key} {}", crate::hex(&Sha256::digest(manifest)))
}

/// The packages the describing program builds on its own, as
/// `(name, version)`: `cargo tree -p <describe>` resolves its features
/// alone, as `cargo build -p` does, with the hack empty.
fn describe_packages(ws: &Path, describe: &str, triple: &str) -> Option<HashSet<(String, String)>> {
    let output = Command::new(cargo())
        .args([
            "tree",
            "-p",
            describe,
            "-e",
            "normal,build",
            "--prefix",
            "none",
        ])
        .args(["-f", "{p}", "--target", triple, "--manifest-path"])
        .arg(ws.join("Cargo.toml"))
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let packages = parse_tree_packages(&text);
    (!packages.is_empty()).then_some(packages)
}

/// The `(name, version)` of each line of `cargo tree -f "{p}"`.
fn parse_tree_packages(text: &str) -> HashSet<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            let version = words.next()?.strip_prefix('v')?;
            Some((name.to_owned(), version.to_owned()))
        })
        .collect()
}

/// The `[target.'<triple>'.dependencies]` and `build-dependencies` of the
/// hack, from `cargo metadata`: every package the workspace member
/// `describe` depends on, normally or to build (`hack` itself left out),
/// with the features Cargo resolved for it; only what builds build scripts
/// as build dependencies.
///
/// Empty unless every one of those packages is one of `own`, what the
/// describing program builds on its own ([`describe_packages`]), and is
/// told apart from every other package by its name and version: features
/// the other programs turn on (`nsh-engine`'s `js`, which the test runner
/// and the hosts take) can add packages to the workspace's graph, and the
/// hack would make the describing program build them (a JS engine it never
/// links). Telling which features are safe would mean redoing Cargo's
/// feature resolution, so such a workspace goes without the hack and each
/// program builds its own copy, as before.
fn hack_dependencies(
    metadata: &serde_json::Value,
    describe: &str,
    hack: &str,
    triple: &str,
    own: &HashSet<(String, String)>,
) -> String {
    use std::collections::{BTreeMap, HashMap};
    let packages: HashMap<&str, &serde_json::Value> = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["id"].as_str()?, p)))
        .collect();
    let nodes: HashMap<&str, &serde_json::Value> = metadata["resolve"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| Some((n["id"].as_str()?, n)))
        .collect();
    let members: HashSet<&str> = metadata["workspace_members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.as_str())
        .collect();
    let name = |id: &str| packages.get(id).and_then(|p| p["name"].as_str());
    let Some(root) = members
        .iter()
        .copied()
        .find(|id| name(id) == Some(describe))
    else {
        return String::new();
    };
    // (package, whether it builds for a build script)
    let mut seen: HashSet<(&str, bool)> = HashSet::new();
    let mut stack = vec![(root, false)];
    while let Some((id, build)) = stack.pop() {
        if !seen.insert((id, build)) {
            continue;
        }
        let Some(node) = nodes.get(id) else { continue };
        // The dependencies only a host's feature turns on are the host's.
        let hosts = packages
            .get(id)
            .map(|p| host_only_dependencies(p, node))
            .unwrap_or_default();
        for dep in node["deps"].as_array().into_iter().flatten() {
            let Some(pkg) = dep["pkg"].as_str() else {
                continue;
            };
            if name(pkg) == Some(hack) || name(pkg).is_some_and(|n| hosts.contains(n)) {
                continue;
            }
            for kind in dep["dep_kinds"].as_array().into_iter().flatten() {
                match kind["kind"].as_str() {
                    None => stack.push((pkg, build)),
                    Some("build") => stack.push((pkg, true)),
                    _ => {}
                }
            }
        }
    }
    // `cargo tree` names a package by name and version only.
    fn identity(p: &serde_json::Value) -> Option<(&str, &str)> {
        Some((p["name"].as_str()?, p["version"].as_str()?))
    }
    let mut sources: HashMap<(&str, &str), usize> = HashMap::new();
    for p in packages.values() {
        if let Some(id) = identity(p) {
            *sources.entry(id).or_default() += 1;
        }
    }
    for &(id, _) in &seen {
        if id == root {
            continue;
        }
        let Some((name, version)) = packages.get(id).and_then(|p| identity(p)) else {
            return String::new();
        };
        if sources.get(&(name, version)) != Some(&1)
            || !own.contains(&(name.to_owned(), version.to_owned()))
        {
            return String::new();
        }
    }
    let mut normal = BTreeMap::new();
    let mut builds = BTreeMap::new();
    let mut keys: HashMap<String, usize> = HashMap::new();
    let mut key_of: HashMap<&str, String> = HashMap::new();
    let mut seen: Vec<(&str, bool)> = seen.into_iter().collect();
    seen.sort();
    for &(id, build) in &seen {
        if id == root {
            continue;
        }
        let Some(package) = packages.get(id) else {
            continue;
        };
        let Some(spec) = hack_spec(package, nodes.get(id).copied()) else {
            continue;
        };
        let key = key_of
            .entry(id)
            .or_insert_with(|| {
                let base = format!(
                    "{}-{}",
                    package["name"].as_str().unwrap_or_default(),
                    package["version"].as_str().unwrap_or_default()
                )
                .replace(['.', '+'], "-");
                let n = keys.entry(base.clone()).or_default();
                *n += 1;
                if *n == 1 { base } else { format!("{base}-{n}") }
            })
            .clone();
        if build {
            builds.insert(key, spec);
        } else {
            normal.insert(key, spec);
        }
    }
    let table = |deps: &BTreeMap<String, String>| {
        deps.iter()
            .map(|(key, spec)| format!("{key} = {spec}\n"))
            .collect::<String>()
    };
    format!(
        "\n[target.{triple:?}.dependencies]\n{}\n[target.{triple:?}.build-dependencies]\n{}",
        table(&normal),
        table(&builds)
    )
}

/// Features of the hosts and runners that need system libraries the
/// describing program and the headless runner never use: Linux's web
/// views (WebKitGTK). The hack leaves them out, with the optional
/// dependencies only they turn on, so `nsh test` builds without those
/// libraries; a Linux host builds the platform's crate (and an app crate
/// on it) once more with them.
const HOST_ONLY_FEATURES: &[(&str, &str)] = &[("nsh-platform-linux", "webview")];

/// The [`HOST_ONLY_FEATURES`] of `package` (`cargo metadata`).
fn host_only_features(package: &serde_json::Value) -> impl Iterator<Item = &'static str> + '_ {
    HOST_ONLY_FEATURES
        .iter()
        .filter(move |(name, _)| package["name"].as_str() == Some(name))
        .map(|&(_, feature)| feature)
}

/// The names of the packages `package`'s resolved `node` depends on only
/// through its [`HOST_ONLY_FEATURES`]: optional dependencies no other
/// feature it has turns on.
fn host_only_dependencies<'a>(
    package: &'a serde_json::Value,
    node: &'a serde_json::Value,
) -> std::collections::HashSet<&'a str> {
    use std::collections::HashSet;
    let hosts: HashSet<&str> = host_only_features(package).collect();
    if hosts.is_empty() {
        return HashSet::new();
    }
    // The dependency each entry of a feature names: `dep:x`, `x`, `x/f`
    // or `x?/f`.
    let named = |feature: &str| -> Vec<&'a str> {
        package["features"][feature]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(|v| {
                let v = v.strip_prefix("dep:").unwrap_or(v);
                let v = v.split('/').next().unwrap_or(v);
                v.strip_suffix('?').unwrap_or(v)
            })
            .collect()
    };
    let (mut only, mut kept) = (HashSet::new(), HashSet::new());
    for feature in node["features"].as_array().into_iter().flatten() {
        let Some(feature) = feature.as_str() else {
            continue;
        };
        match hosts.contains(feature) {
            true => only.extend(named(feature)),
            false => kept.extend(named(feature)),
        }
    }
    package["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["optional"].as_bool() == Some(true))
        .filter_map(|d| {
            let name = d["name"].as_str()?;
            let key = d["rename"].as_str().unwrap_or(name);
            (only.contains(key) && !kept.contains(key)).then_some(name)
        })
        .collect()
}

/// How the hack names `package` (`cargo metadata`), with the features its
/// node resolved but its [`HOST_ONLY_FEATURES`]: a crates.io version, a
/// path, or a Git source with the reference Cargo.lock has; `None` for
/// other registries.
fn hack_spec(package: &serde_json::Value, node: Option<&serde_json::Value>) -> Option<String> {
    let name = package["name"].as_str()?;
    let features: Vec<String> = node
        .and_then(|n| n["features"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str())
        .filter(|f| !host_only_features(package).any(|h| h == *f))
        .map(|f| format!("{f:?}"))
        .collect();
    let source = match package["source"].as_str() {
        None => {
            let dir = Path::new(package["manifest_path"].as_str()?).parent()?;
            format!("path = {:?}", dir.to_string_lossy())
        }
        Some(
            "registry+https://github.com/rust-lang/crates.io-index"
            | "sparse+https://index.crates.io/",
        ) => format!("version = \"{}\"", package["version"].as_str()?),
        Some(git) => {
            let url = git.strip_prefix("git+")?;
            let url = url.split('#').next()?;
            let (url, query) = url.split_once('?').unwrap_or((url, ""));
            let mut spec = format!("git = {url:?}");
            for pair in query.split('&').filter(|p| !p.is_empty()) {
                let (key, value) = pair.split_once('=')?;
                if !matches!(key, "branch" | "tag" | "rev") {
                    return None;
                }
                spec.push_str(&format!(", {key} = {value:?}"));
            }
            spec
        }
    };
    Some(format!(
        "{{ package = {name:?}, {source}, default-features = false, features = [{}] }}",
        features.join(", ")
    ))
}

/// What a generated crate names of a platform crate's features: all but `js`
/// and the standard JS modules, which a Rust app does not run, and those
/// only some platform crates have ([`rust_app_platform`]).
pub(crate) const RUST_APP_PLATFORM: &str = ", default-features = false, features = [\"shader\", \"editor\", \"emoji-picker\", \"highlight\", \"math\", \"plot\", \"rich-editor\", \"term\", \"websocket\", \"updater\", \"svg\"]";

/// The features [`rust_app_platform`] names for `platform`.
fn rust_app_platform_features(platform: &str) -> Vec<&'static str> {
    let own: &[&str] = match platform {
        "nsh-platform-linux" => &["net", "sound", "webp"],
        "nsh-platform-windows" => &["net", "webp"],
        _ => &[],
    };
    let (_, list) = RUST_APP_PLATFORM
        .split_once('[')
        .expect("RUST_APP_PLATFORM lists features");
    list.trim_end_matches(']')
        .split(", ")
        .map(|f| f.trim_matches('"'))
        .chain(own.iter().copied())
        .collect()
}

/// How the `nsh init` template's crate names the platform crate
/// `platform`: only `svg` (an image's format depends on data, D-0695) and
/// Linux's and Windows' `net` (`fetch` and remote images), as a TSX app's
/// package keeps whatever it imports. `nsh run` turns every other feature
/// on and a package those the app's code uses ([`rust_runner_features`]),
/// so the editors, charts, shaders and the rest are not in every package
/// (#3961).
pub(crate) fn rust_template_platform(platform: &str) -> String {
    match platform {
        "nsh-platform-linux" | "nsh-platform-windows" => {
            ", default-features = false, features = [\"svg\", \"net\"]".to_owned()
        }
        _ => ", default-features = false, features = [\"svg\"]".to_owned(),
    }
}

/// [`RUST_APP_PLATFORM`] for the platform crate `platform` (Linux, macOS,
/// Windows, iOS, Android), with the features only it has: `net` (HTTP on
/// ureq) on Linux and Windows, whose `fetch` and remote images are not the
/// system's, as is not their `webp` (image-webp), and Linux's `sound`
/// (GStreamer).
/// Cargo resolves a workspace's
/// dependencies for every target, so a feature named on a crate that lacks
/// it fails every build of the generated workspace, a web one included.
pub(crate) fn rust_app_platform(platform: &str) -> String {
    let own = match platform {
        "nsh-platform-linux" => ", \"net\", \"sound\", \"webp\"]",
        "nsh-platform-windows" => ", \"net\", \"webp\"]",
        _ => return RUST_APP_PLATFORM.to_owned(),
    };
    RUST_APP_PLATFORM.replacen(']', own, 1)
}
/// `nsh-base`'s features the hosts and runners name: they show TextView's
/// code blocks highlighted, whatever `nsh-base`'s defaults are.
const HIGHLIGHT: &str = ", features = [\"highlight\"]";

/// Whether the crate in `dir` depends on `name` (`[dependencies]`, on any
/// target; not dev or build dependencies), by its key or the table it
/// opens (`[dependencies.nsh-base]`). A renamed dependency (`package = …`)
/// is not told.
fn declares(dir: &Path, name: &str) -> bool {
    let Ok(manifest) = fs::read_to_string(dir.join("Cargo.toml")) else {
        return false;
    };
    let normal = |table: &str| {
        table == "dependencies"
            || table.ends_with(".dependencies")
            || table.starts_with("dependencies.")
            || table.contains(".dependencies.")
    };
    toml_tables(&manifest).any(|(table, line)| {
        if !normal(table) {
            return false;
        }
        if table.rsplit('.').next() == Some(name) && !table.ends_with("dependencies") {
            return true;
        }
        line.split('=')
            .next()
            .and_then(|key| key.trim().split('.').next())
            .is_some_and(|key| key.trim().trim_matches('"') == name)
    })
}

/// The checkout of nsh the crate directory `path` is in: the nearest
/// directory above it with `crates/nsh-core` (GPUI's crates are in
/// `crates/gpui`, a level deeper).
fn checkout_of(path: &Path) -> Option<PathBuf> {
    let path = dunce::canonicalize(path).ok()?;
    path.ancestors()
        .find(|dir| dir.join("crates/nsh-core/Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

/// Stops a Git pin this `nsh` cannot honor: the checkout's locked revision
/// must be `built`'s when both are known, and its workspace version must be
/// [`VERSION`] when they are not.
fn check_checkout(checkout: &Path, rev: Option<&str>, built: &str) -> anyhow::Result<()> {
    let rev = rev.map(str::to_owned).or_else(|| checkout_rev(checkout));
    match (rev.as_deref(), built) {
        (Some(rev), built) if built != "unknown" => {
            if rev != built {
                bail!(
                    "this app pins nsh at {rev}, but this nsh is built from {built}; \
                     update the pin to this nsh's revision, or build the pinned revision"
                );
            }
        }
        _ => {
            let version = checkout_version(checkout)?;
            if version != VERSION {
                bail!(
                    "this app pins nsh at a checkout of {version}, but this nsh is {VERSION}; \
                     update the pin to this nsh's revision, or build the pinned revision"
                );
            }
        }
    }
    Ok(())
}

/// The revision of the Git checkout `dir` (`git rev-parse HEAD`), when it is
/// one (`dir` holds the repository, as Cargo's checkouts do) and Git can
/// read it.
fn checkout_rev(dir: &Path) -> Option<String> {
    if !dir.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let rev = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (rev.len() == 40 && rev.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(rev)
}

/// The version of the nsh checkout `dir` (`[workspace.package]` of its
/// `Cargo.toml`), for a checkout Git cannot read.
fn checkout_version(dir: &Path) -> anyhow::Result<String> {
    let manifest = dir.join("Cargo.toml");
    let text =
        fs::read_to_string(&manifest).with_context(|| format!("read {}", manifest.display()))?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[workspace.package]";
        } else if in_package
            && let Some(value) = line.strip_prefix("version")
            && let Some(value) = value.trim_start().strip_prefix('=')
        {
            return Ok(value.trim().trim_matches('"').to_owned());
        }
    }
    bail!("{}: no [workspace.package] version", manifest.display())
}

/// The root component of a Rust app (`nsh.json` `"root"`), as the
/// generated runners make it ([`root_fn`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RootConfig {
    /// Its path in the app's crate (`App`, `shell::Gallery`).
    component: String,
    /// `"light"` / `"dark"`; `None`: the system's.
    appearance: Option<String>,
    /// The app's id (`nsh.json` `"id"`), which names where it keeps its
    /// data.
    app_id: Option<String>,
    /// `"statusBar"` (JSON, checked): the status bar's default.
    status_bar: Option<String>,
    /// `"schemes"`' schemes (checked, lower case): the URL schemes the
    /// app claims.
    url_schemes: Vec<String>,
    /// `"links"` as `{"links": [...]}` (JSON, checked: those it cannot read
    /// whole left out): the web links that open the app.
    links: Option<String>,
    /// `"window"` (JSON, checked): the main window's launch options.
    window: Option<String>,
    /// `"application"` (JSON, checked): the app's lifecycle options.
    application: Option<String>,
    /// `"capabilities"` (JSON, as this NSH reads it: what it does not know
    /// left out): what the app may reach.
    capabilities: Option<String>,
    /// The app's translations (`locales/`) as JSON, written to the
    /// workspace and compiled into the runners.
    translations: Option<PathBuf>,
    /// What the root reports as the app (`appInfo()`'s JSON): `nsh.json`'s
    /// in development, the package's when this command packages
    /// ([`PACKAGE`]).
    app_info: String,
}

/// Whether `entry` is a Rust app's (`entry::resolve` gives its `nsh.json`
/// when it declares a `"root"`): it runs with no JS.
pub(crate) fn is_root(entry: &Path) -> bool {
    entry
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("nsh.json"))
}

/// A workspace with no crates of the app's, for `nsh package` of a TSX
/// app: its release runner built here with only the native features its
/// bundle reaches, instead of the prebuilt one that has all of them. nsh's
/// crates come from the local checkout, the nightly commit, or the published release.
pub(crate) fn runner_only(entry: &Path) -> anyhow::Result<RustApp> {
    let entry = dunce::canonicalize(entry)
        .with_context(|| format!("entry not found: {}", entry.display()))?;
    let dir = &dunce::canonicalize(crate::entry::app_dir(&entry))?;
    let nsh = Nsh::for_app(&[])?;
    let nsh = nshx_tag::runner_nsh(nsh, &dir.join(".nsh/rust"))?;
    let watched = watched(&[], nsh.source());
    // A TSX app packaged from flags alone has no `nsh.json`: the runtime's.
    let manifest: Option<serde_json::Value> =
        match nsh_bundler::app_dir::read(&dir.join("nsh.json")) {
            Ok(text) => Some(serde_json::from_str(&text).context("nsh.json is not JSON")?),
            Err(_) => None,
        };
    let minimums = match &manifest {
        Some(config) => AppleMinimums::of(config)?,
        None => AppleMinimums::default(),
    };
    let ios_simulator = IosSimulatorConfig::of(&entry, manifest.as_ref());
    let app = RustApp {
        workspace: dir.join(".nsh/rust"),
        nsh,
        crates: Vec::new(),
        watched,
        // A TSX app packaged from flags alone has no manifest of its own.
        watch_ignored: Vec::new(),
        root: None,
        retargeted: false,
        unify: true,
        modules: Vec::new(),
        minimums,
        ios_simulator,
        shared: false,
    };
    app.write_workspace()?;
    Ok(app)
}

/// The `"rust"` crates of the app whose entry is `entry`, if it has any.
/// `unify`: the command builds programs for this machine besides the
/// describing one ([`RustApp::unify_features`]).
/// `target`: the one whose hosts or runtime the command builds, which
/// links only the nshm the app lists for it (`None`: every target,
/// [`crate::nshm::crates`]).
pub(crate) fn of(
    entry: &Path,
    unify: bool,
    target: Option<nsh_core::platform::Os>,
) -> anyhow::Result<Option<RustApp>> {
    let entry = dunce::canonicalize(entry)
        .with_context(|| format!("entry not found: {}", entry.display()))?;
    let dir = &dunce::canonicalize(crate::entry::app_dir(&entry))?;
    let Ok(text) = nsh_bundler::app_dir::read(&dir.join("nsh.json")) else {
        return Ok(None);
    };
    let config: serde_json::Value = serde_json::from_str(&text).context("nsh.json is not JSON")?;
    let rust = config.get("rust");
    // The app's own crates, then the nshm it installed (`nsh add`):
    // one list of UI sets, checked together.
    let mut crates = match rust {
        Some(rust) => crates(dir, rust)?,
        None => Vec::new(),
    };
    // nsh's crates come from where the app's own crates take them; an
    // nshm's requirement on them is patched to that place. An app with
    // nshm only builds with this CLI's, as a TSX app's runner does
    // ([`runner_only`]). nsh's own nshm come from there too: found only
    // when the nshm need it.
    let found = std::cell::OnceCell::new();
    let nsh_of = || -> anyhow::Result<Nsh> {
        if let Some(nsh) = found.get() {
            return Ok(Nsh::clone(nsh));
        }
        let nsh = Nsh::for_app(&crates)?;
        Ok(found.get_or_init(|| nsh).clone())
    };
    let modules = crate::nshm::crates(dir, &config, &nsh_of, target)?;
    if rust.is_none() && modules.is_empty() {
        return Ok(None);
    }
    let nsh = nsh_of()?;
    // nsh's own nshm are linked as nsh's crates are, never patched.
    let module_patches = modules
        .iter()
        .filter(|(_, c)| !c.is_nsh())
        .map(|(url, c)| (url.clone(), c.package.clone(), c.dir.clone()))
        .collect();
    // The nshm the app's own crates depend on through Cargo: linked after
    // those `nsh.json` lists, so their entries run as an installed nshm's
    // do.
    let found = cargo_nshm(&crates)?;
    if !modules.is_empty() || !found.is_empty() {
        let mut named: Vec<(String, AppCrate)> = crates
            .iter()
            .map(|c| (c.dir.display().to_string(), c.clone()))
            .collect();
        let installed: Vec<String> = modules.iter().map(|(_, c)| c.name()).collect();
        named.extend(modules);
        crates = with_found(named, &installed, found)?;
    }
    let own: Vec<AppCrate> = crates.iter().filter(|c| !c.is_fetched()).cloned().collect();
    let watched = watched(&own, nsh.source());
    let watch_ignored = crate::dev::ignored_dirs(
        &config
            .get("watch")
            .and_then(|w| serde_json::from_value::<crate::package::WatchConfig>(w.clone()).ok())
            .map(|w| w.ignore)
            .unwrap_or_default(),
        dir,
    );
    let minimums = AppleMinimums::of(&config)?;
    let ios_simulator = IosSimulatorConfig::of(&entry, Some(&config));
    // Only installed nshm, with a released or nightly nsh: nothing of the
    // build is the app's, so every app with these nshm shares it.
    let installed = nsh_bundler::nshm::installed_dir().and_then(|d| dunce::canonicalize(d).ok());
    let shared = rust.is_none()
        && !is_root(&entry)
        && matches!(nsh, Nsh::Registry | Nsh::Nightly(_))
        && !crates.is_empty()
        && crates
            .iter()
            .all(|c| installed.as_ref().is_some_and(|d| c.dir.starts_with(d)));
    let workspace = if shared {
        // The app's own generated workspace, from before it shared one, is
        // a build nothing uses any more.
        let own = dir.join(".nsh/rust");
        if own.is_dir() {
            let _ = fs::remove_dir_all(&own);
        }
        let workspace = shared_workspace(&crates, unify, &minimums)?;
        if IN_PREBUILD.load(std::sync::atomic::Ordering::Relaxed) {
            hold_prebuild(&workspace)?;
        } else {
            wait_for_prebuild(&workspace)?;
        }
        workspace
    } else {
        // `check` and `build` describe the app without the features
        // `test`/`run`/`dev` unify (and the reverse): `unify_features`
        // writes a different hack for each, so keying one directory by the
        // mode keeps the two from rewriting each other's hack — and Cargo
        // from rebuilding its crates every switch. One-time cost: each
        // mode's first build in the other's directory compiles fresh.
        dir.join(if unify {
            ".nsh/rust".to_owned()
        } else {
            ".nsh/rust-describe".to_owned()
        })
    };
    let retargeted = retargeted(&crates, &nsh)?;
    let root = if is_root(&entry) {
        Some(root_config(dir, &config, &workspace, target)?)
    } else {
        None
    };
    let app = RustApp {
        workspace,
        nsh,
        crates,
        watched,
        watch_ignored,
        root,
        retargeted,
        unify,
        modules: module_patches,
        minimums,
        ios_simulator,
        shared,
    };
    app.write_workspace()?;
    Ok(Some(app))
}

/// How long a shared build nobody used stays on this machine.
const SHARED_KEPT: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);

/// The workspace of the apps whose Rust is the installed nshm `crates`
/// only: `~/.nsh/builds/<fingerprint>`, after what decides the build (this
/// nsh, the nshm in order with their features, `unify`, the Apple
/// minimums). Its binaries are built once and kept; builds no app used for
/// [`SHARED_KEPT`] are removed as a new one starts.
fn shared_workspace(
    crates: &[AppCrate],
    unify: bool,
    minimums: &AppleMinimums,
) -> anyhow::Result<PathBuf> {
    use sha2::Digest as _;
    let builds = nsh_bundler::nshm::home()
        .context("no home directory to build nshm in: set NSH_HOME")?
        .join("builds");
    let mut hash = sha2::Sha256::new();
    hash.update(env!("CARGO_PKG_VERSION"));
    hash.update(env!("NSH_GIT_SHA_FULL"));
    for c in crates {
        hash.update(format!(
            "\0{}\0{}\0{:?}",
            c.package,
            c.dir.display(),
            c.features
        ));
    }
    hash.update(format!("\0{unify}\0{minimums:?}"));
    let id: String = hash.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = builds.join(id);
    let used = dir.join(".used");
    let inputs = SharedInputs::of(crates, unify, minimums);
    if !dir.is_dir() {
        prune_shared(&builds);
        // A new build compiles nsh's crates and the nshm again (the
        // dependencies they share with an earlier build come from the
        // shared target directory): say what made it new.
        let reasons = SharedInputs::closest(&builds)
            .into_iter()
            .filter(|earlier| earlier.shares_nshm(&inputs))
            .map(|earlier| inputs.changed_since(&earlier))
            .min_by_key(Vec::len);
        match reasons {
            Some(reasons) if !reasons.is_empty() => ui::note(format!(
                "Building the app's nshm anew: {}",
                reasons.join(", ")
            )),
            Some(_) => ui::note("Building the app's nshm anew"),
            None => ui::note("Building the app's nshm: no earlier build of them on this machine"),
        }
    }
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // What decided it, for the next new build to compare with.
    if let Ok(text) = serde_json::to_string_pretty(&inputs) {
        let _ = write(&dir.join(SharedInputs::FILE), &text);
    }
    // Its last use, for [`prune_shared`].
    fs::write(&used, "").with_context(|| format!("writing {}", used.display()))?;
    Ok(dir)
}

/// The log of the background build [`spawn_prebuild`] starts, in
/// `~/.nsh/builds`.
const PREBUILD_LOG: &str = "prebuild.log";

/// The file a background build ([`prebuild_shared`]) holds locked in the
/// shared build while it builds.
const PREBUILD_LOCK: &str = ".prebuild.lock";

/// Starts building, in the background, what `nsh run` builds for the app
/// in `app_dir` when its Rust is installed nshm only ([`shared_workspace`]),
/// with the nsh at `exe`: `nsh add` and `nsh upgrade` call it, so the
/// first `nsh run` after them finds nsh's crates and the nshm built, or
/// waits for that build ([`wait_for_prebuild`]) instead of making another.
/// An app with crates of its own builds as it did; nothing starts from a
/// checkout's nsh, on CI or with `NSH_PREBUILD=0`.
pub(crate) fn spawn_prebuild(exe: &Path, app_dir: &Path) {
    // Only a released or nightly nsh shares builds ([`RustApp::of`]); a
    // checkout's builds the app's own workspace.
    if cfg!(test)
        || crate::runtime::cli_checkout().is_some()
        || env::var_os("CI").is_some_and(|v| !v.is_empty())
        || env::var_os("NSH_PREBUILD").is_some_and(|v| v == "0")
    {
        return;
    }
    let Ok(text) = nsh_bundler::app_dir::read(&app_dir.join("nsh.json")) else {
        return;
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    // Its own crates (`"rust"`, a Rust app's `"root"`) build in the app's
    // workspace, and nshm only through `"dependencies"`.
    if config.get("rust").is_some()
        || config.get("root").is_some()
        || config
            .get("dependencies")
            .and_then(serde_json::Value::as_object)
            .is_none_or(|deps| {
                // A directory's nshm builds in the app's own workspace.
                deps.is_empty() || deps.values().any(|d| d.get("path").is_some())
            })
    {
        return;
    }
    let Some(builds) = nsh_bundler::nshm::home().map(|h| h.join("builds")) else {
        return;
    };
    let log = builds.join(PREBUILD_LOG);
    let Ok(out) = fs::create_dir_all(&builds).and_then(|()| fs::File::create(&log)) else {
        return;
    };
    let Ok(err) = out.try_clone() else {
        return;
    };
    let mut cmd = Command::new(exe);
    if ui::verbose() {
        cmd.arg("--verbose");
    }
    cmd.arg("prebuild")
        .arg(app_dir)
        .current_dir(app_dir)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    // Not ended with the terminal or the command that started it; on
    // Windows with a hidden console, which Cargo and rustc inherit.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut cmd,
        windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP
            | windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
    match cmd.spawn() {
        Ok(_) => ui::note(format!(
            "building the app's nshm in the background for `nsh run` (log: {})",
            ui::path(&log)
        )),
        Err(e) => ui::debug(format!("no background build of the app's nshm: {e}")),
    }
}

/// `nsh prebuild <app>` ([`spawn_prebuild`]): builds what `nsh run` on this
/// machine builds first for an app whose Rust is installed nshm only (the
/// program that describes it and the development host), holding
/// [`PREBUILD_LOCK`] in its shared build meanwhile. Any other app: nothing.
pub(crate) fn prebuild_shared(dir: &Path) -> anyhow::Result<()> {
    let target = crate::run::Target::native();
    // As `nsh run` for this machine: its host shares the describing
    // program's build (`shares_dev_build`).
    let unify = target != crate::run::Target::Web;
    // `of` takes an entry and looks for the app from its directory: the
    // app's entry as `nsh run` finds it (a Rust app's root `nsh.json`, else
    // its `"entry"` or `App.tsx`), not the directory, whose parent is not
    // the app's.
    let entry = crate::entry::resolve(dir)?;
    // The build is held from the moment its directory is known (`of`,
    // [`hold_prebuild`]), so an `nsh run` started meanwhile waits for it.
    IN_PREBUILD.store(true, std::sync::atomic::Ordering::Relaxed);
    let Some(app) = of(&entry, unify, Some(target.os()))? else {
        ui::debug("no Rust in the app: nothing to build");
        return Ok(());
    };
    if !app.shared {
        ui::debug("the app builds in its own workspace: nothing to build");
        return Ok(());
    }
    set_current(app.clone());
    let started = std::time::Instant::now();
    app.describe()?;
    crate::runtime::file(target.platform(), false)?;
    ui::done(format!(
        "built the app's nshm for `nsh run` in {}",
        ui::duration(started.elapsed())
    ));
    Ok(())
}

/// Set in `nsh prebuild` ([`prebuild_shared`]): [`of`] then holds the
/// shared build's [`PREBUILD_LOCK`] ([`hold_prebuild`]) instead of waiting
/// on it.
static IN_PREBUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Locks [`PREBUILD_LOCK`] in the shared build `workspace` for the rest of
/// this process (`nsh prebuild`), after any other background build of it.
fn hold_prebuild(workspace: &Path) -> anyhow::Result<()> {
    static HELD: std::sync::Mutex<Option<fs::File>> = std::sync::Mutex::new(None);
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(workspace.join(PREBUILD_LOCK))?;
    file.lock()?;
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    Ok(())
}

/// Waits for the background build of the shared build `workspace`
/// ([`prebuild_shared`]), if one is running, saying so: the command then
/// finds what it built instead of building it beside it.
fn wait_for_prebuild(workspace: &Path) -> anyhow::Result<()> {
    let Ok(file) = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(workspace.join(PREBUILD_LOCK))
    else {
        return Ok(());
    };
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => {
            let log = workspace
                .parent()
                .map(|builds| builds.join(PREBUILD_LOG))
                .unwrap_or_default();
            // A line, not a spinner: also in logs and with `--verbose`.
            ui::note(format!(
                "waiting for the background build of the app's nshm (log: {})",
                ui::path(&log)
            ));
            let started = std::time::Instant::now();
            file.lock()
                .context("waiting for the background build of the app's nshm")?;
            ui::done(format!(
                "waited {} for the background build",
                ui::duration(started.elapsed())
            ));
            Ok(())
        }
        Err(std::fs::TryLockError::Error(_)) => Ok(()),
    }
}

/// What decides a shared build ([`shared_workspace`]), in words: kept in
/// it as [`SharedInputs::FILE`], so a new build can say which of them
/// changed since an earlier one (an nsh upgrade, an nshm's version or
/// features, the Apple minimums).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct SharedInputs {
    /// This nsh: its version and revision.
    nsh: String,
    /// The nshm in order: package, installed version, features.
    nshm: Vec<(String, String, Vec<String>)>,
    unify: bool,
    minimums: String,
}

impl SharedInputs {
    const FILE: &str = "inputs.json";

    fn of(crates: &[AppCrate], unify: bool, minimums: &AppleMinimums) -> Self {
        let sha = env!("NSH_GIT_SHA_FULL");
        SharedInputs {
            nsh: format!("{VERSION} ({})", &sha[..sha.len().min(9)]),
            nshm: crates
                .iter()
                .map(|c| {
                    // `~/.nsh/nshms/<name>/<version>`, a Git one's
                    // directory its revision.
                    let version = c
                        .dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (c.package.clone(), version, c.features.clone())
                })
                .collect(),
            unify,
            minimums: minimums.to_string(),
        }
    }

    /// The inputs the builds in `builds` recorded, most recently used
    /// first (builds from before the record have none).
    fn closest(builds: &Path) -> Vec<SharedInputs> {
        let Ok(entries) = fs::read_dir(builds) else {
            return Vec::new();
        };
        let mut found: Vec<(std::time::SystemTime, SharedInputs)> = entries
            .flatten()
            .filter_map(|entry| {
                let text = fs::read_to_string(entry.path().join(Self::FILE)).ok()?;
                let inputs = serde_json::from_str(&text).ok()?;
                let used = fs::metadata(entry.path().join(".used"))
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                Some((used, inputs))
            })
            .collect();
        found.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
        found.into_iter().map(|(_, inputs)| inputs).collect()
    }

    /// Whether it builds one of the nshm `other` builds: an earlier build
    /// of the same app, rather than of another.
    fn shares_nshm(&self, other: &SharedInputs) -> bool {
        self.nshm
            .iter()
            .any(|(p, ..)| other.nshm.iter().any(|(q, ..)| p == q))
    }

    /// What differs from `earlier`, in words: `nsh 0.8.0 (…) → 0.8.1 (…)`,
    /// `nsh-omarchy 0.3.0 → 0.4.0`, `nsmetry added`, ….
    fn changed_since(&self, earlier: &SharedInputs) -> Vec<String> {
        let mut changes = Vec::new();
        if self.nsh != earlier.nsh {
            changes.push(format!("nsh {} → {}", earlier.nsh, self.nsh));
        }
        for (package, version, features) in &self.nshm {
            match earlier.nshm.iter().find(|(p, ..)| p == package) {
                None => changes.push(format!("{package} added")),
                Some((_, was, had)) => {
                    if was != version {
                        changes.push(format!("{package} {was} → {version}"));
                    }
                    if had != features {
                        changes.push(format!(
                            "{package} features [{}] → [{}]",
                            had.join(", "),
                            features.join(", ")
                        ));
                    }
                }
            }
        }
        for (package, ..) in &earlier.nshm {
            if !self.nshm.iter().any(|(p, ..)| p == package) {
                changes.push(format!("{package} removed"));
            }
        }
        if self.minimums != earlier.minimums {
            changes.push(format!(
                "Apple minimums {} → {}",
                earlier.minimums, self.minimums
            ));
        }
        if self.unify != earlier.unify {
            changes.push(if self.unify {
                "built with this machine's hosts".to_owned()
            } else {
                "built without this machine's hosts".to_owned()
            });
        }
        changes
    }
}

/// Removes the shared builds in `builds` no app used for [`SHARED_KEPT`].
fn prune_shared(builds: &Path) {
    let Ok(entries) = fs::read_dir(builds) else {
        return;
    };
    for entry in entries.flatten() {
        let unused = fs::metadata(entry.path().join(".used"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > SHARED_KEPT);
        if unused {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The crates `rust` (`nsh.json` `"rust"` of the app in `dir`) lists: a
/// crate's directory or a list of them. Each is checked as the workspace
/// is written: two of the same package or the same specifier
/// (`#[native_module("…")]`, [`specifier_of`]) would make two sets one
/// import cannot tell apart.
fn crates(dir: &Path, rust: &serde_json::Value) -> anyhow::Result<Vec<AppCrate>> {
    const WHAT: &str = "nsh.json: \"rust\" is the path of the app's crate (\".\", \"native\") or a list of them (\"native/charts\", \"native/storage\")";
    let paths: Vec<&str> = match rust {
        serde_json::Value::String(path) => vec![path],
        serde_json::Value::Array(paths) if !paths.is_empty() => paths
            .iter()
            .map(|p| p.as_str().context(WHAT))
            .collect::<anyhow::Result<_>>()?,
        _ => bail!(WHAT),
    };
    let mut crates: Vec<(String, AppCrate)> = Vec::new();
    for path in paths {
        let dir = dunce::canonicalize(dir.join(path))
            .with_context(|| format!("nsh.json: \"rust\": no crate at {path}"))?;
        let package = package_name(&dir.join("Cargo.toml"))?;
        crates.push((path.to_owned(), AppCrate::new(package, dir)));
    }
    check_crates(&crates)?;
    Ok(crates.into_iter().map(|(_, c)| c).collect())
}

/// Checks the crates the app links (`"rust"`'s and the nshm's, each
/// with how `nsh.json` names it): two of the same directory, package or
/// specifier (`#[native_module("…")]`, [`specifier_of`]) would make two
/// sets one import cannot tell apart.
pub(crate) fn check_crates(crates: &[(String, AppCrate)]) -> anyhow::Result<()> {
    for (i, (path, krate)) in crates.iter().enumerate() {
        let before = &crates[..i];
        if let Some((other, _)) = before.iter().find(|(_, c)| c.dir == krate.dir) {
            bail!("nsh.json: \"rust\" lists the crate {other} twice ({path})");
        }
        // Cargo takes `-` and `_` in names as one: so do the names the
        // generated code links the crates by.
        if let Some((other, first)) = before.iter().find(|(_, c)| c.name() == krate.name()) {
            let same = if first.package == krate.package {
                format!("are both the package `{}`", krate.package)
            } else {
                format!(
                    "are the packages `{}` and `{}`, one name to Cargo",
                    first.package, krate.package
                )
            };
            bail!(
                "nsh.json: {other} and {path} {same}: give each crate a [package] name of its own"
            );
        }
    }
    let mut specifiers: Vec<(&str, String)> = Vec::new();
    for (path, krate) in crates {
        let Some(specifier) = specifier_of(&krate.dir) else {
            continue;
        };
        if let Some((other, _)) = specifiers.iter().find(|(_, s)| *s == specifier) {
            bail!(
                "nsh.json: {other} and {path} both have `#[native_module({specifier:?})]`: give each crate a specifier of its own, the one its TSX imports it by"
            );
        }
        specifiers.push((path, specifier));
    }
    Ok(())
}

/// The specifier of the `#[native_module("…")]` at the root of the crate
/// in `dir` (its `[lib] path`, or `src/lib.rs`), if it has one; the build
/// fails on a crate without one ([`RustApp::app_sets`]).
pub(crate) fn specifier_of(dir: &Path) -> Option<String> {
    let code = lib_source(dir)?;
    code.lines().find_map(|line| {
        const ATTR: &str = "native_module";
        let attr = line.trim().strip_prefix("#[")?;
        let rest = attr[attr.find(ATTR)? + ATTR.len()..].trim_start();
        let rest = rest.strip_prefix('(')?.trim_start().strip_prefix('"')?;
        Some(rest[..rest.find('"')?].to_owned())
    })
}

/// The source of the root of the crate in `dir`: its `[lib] path`, or
/// `src/lib.rs`.
fn lib_source(dir: &Path) -> Option<String> {
    let manifest = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let lib = toml_tables(&manifest)
        .find_map(|(table, line)| {
            (table == "lib")
                .then(|| toml_string(line, "path"))
                .flatten()
        })
        .unwrap_or_else(|| "src/lib.rs".to_owned());
    fs::read_to_string(dir.join(lib)).ok()
}

/// Whether the crate in `dir` registers nothing: its root is `use` items of
/// nsh-core and the standard library, lint attributes and at most one
/// `#[native_module("…")]` entry with an empty body, and nothing else (no
/// `mod`, no other item, no `use` of another crate, which links it). Such a crate only carries an nshm's `nsh.json` and
/// TSX to crates.io, so the nshm is TSX-only ([`crate::nshm`]): linking it
/// would build a host for nothing. Anything this does not recognize counts as
/// registering something.
pub(crate) fn registers_nothing(dir: &Path) -> bool {
    lib_source(dir).is_some_and(|code| {
        // A root that names `native_module` in a form [`specifier_of`] does
        // not read (an attribute over several lines) is not taken for none.
        is_empty_entry(&code) || !code.contains("native_module")
    })
}

fn is_empty_entry(code: &str) -> bool {
    let code = without_comments(code);
    let mut rest = code.trim_start();
    let mut entry = false;
    while !rest.is_empty() {
        // `use …;`, `pub use …;`, `pub(crate) use …;`.
        let item = rest
            .strip_prefix("pub(crate)")
            .or_else(|| rest.strip_prefix("pub"))
            .unwrap_or(rest)
            .trim_start();
        if let Some(path) = item
            .strip_prefix("use")
            .filter(|p| p.starts_with(char::is_whitespace))
        {
            let Some(end) = path.find(';') else {
                return false;
            };
            // Only nsh-core's and the standard library's names: a `use` of
            // another crate links it, and it may register on its own.
            let used: String = path[..end].split_whitespace().collect();
            let used = used.strip_prefix("::").unwrap_or(&used);
            let std = ["nsh_core::", "std::", "core::", "alloc::"];
            if !std.iter().any(|p| used.starts_with(p)) || used.contains("as_") {
                return false;
            }
            rest = path[end + 1..].trim_start();
            continue;
        }
        let Some(attr) = rest.strip_prefix('#') else {
            break;
        };
        let (inner, attr) = match attr.strip_prefix('!') {
            Some(a) => (true, a),
            None => (false, attr),
        };
        let Some(end) = closing_bracket(attr) else {
            return false;
        };
        let body: String = attr[1..end].split_whitespace().collect();
        let lint = ["allow(", "warn(", "deny(", "forbid(", "expect("];
        if !inner && !entry && body.contains("native_module(") {
            entry = true;
        } else if !(inner && lint.iter().any(|l| body.starts_with(l))) {
            return false;
        }
        rest = attr[end + 1..].trim_start();
    }
    if !entry {
        return false;
    }
    // What is left is the entry: `[pub] fn name(args) {}`, and nothing after.
    let rest: String = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    let rest = rest.strip_prefix("pub ").unwrap_or(&rest);
    let Some(rest) = rest.strip_prefix("fn ") else {
        return false;
    };
    let Some(open) = rest.find('(') else {
        return false;
    };
    let name = rest[..open].trim();
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return false;
    }
    let Some(close) = rest[open..].find(')') else {
        return false;
    };
    let args = &rest[open + 1..open + close];
    if args.contains(['{', '}', ';']) {
        return false;
    }
    let body: String = rest[open + close + 1..].split_whitespace().collect();
    body == "{}"
}

/// `code` without its `//` and `/* */` comments (string literals are not
/// told apart: a `//` inside one makes the code look like something else,
/// which only ever counts as registering something).
fn without_comments(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(i) = rest.find('/') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("//") {
            rest = tail.find('\n').map_or("", |n| &tail[n..]);
        } else if let Some(block) = tail.strip_prefix("/*") {
            out.push(' ');
            rest = block.find("*/").map_or("", |n| &block[n + 2..]);
        } else {
            out.push('/');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// The index of the `]` closing the attribute `attr` opens with `[`.
fn closing_bracket(attr: &str) -> Option<usize> {
    if !attr.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    for (i, c) in attr.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The nshm the app's `crates` depend on through Cargo, transitively,
/// each with how errors name it: the packages of their dependency graph
/// (normal dependencies, on any target; not nsh's own crates) that depend
/// on nsh-core and have a `#[native_module("…")]` at their root, which is
/// how `nsh add` tells an nshm ([`specifier_of`]). Each package once, in
/// the order of their names (then of Cargo's ids: versions and sources),
/// linked from where Cargo takes it for the app's crates ([`Link::Cargo`]).
fn cargo_nshm(crates: &[AppCrate]) -> anyhow::Result<Vec<(String, AppCrate)>> {
    let mut found: Vec<(String, String, AppCrate)> = Vec::new();
    for c in crates {
        let manifest = c.dir.join("Cargo.toml");
        let output = Command::new(cargo())
            .args(["metadata", "--format-version", "1", "--manifest-path"])
            .arg(&manifest)
            .output()
            .context("run cargo metadata (is Rust installed?)")?;
        if !output.status.success() {
            bail!(
                "cargo cannot resolve the dependencies of {}:\n{}",
                manifest.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).context("cargo metadata's output")?;
        if let Some(message) = stale_nsh_core(&metadata, env!("CARGO_PKG_VERSION")) {
            bail!("{message}");
        }
        for (id, label, krate) in nshm_in(&metadata, &manifest)? {
            if !found.iter().any(|(seen, ..)| *seen == id) {
                found.push((id, label, krate));
            }
        }
    }
    found.sort_by(|(a, _, x), (b, _, y)| (&x.package, a).cmp(&(&y.package, b)));
    Ok(found
        .into_iter()
        .map(|(_, label, krate)| (label, krate))
        .collect())
}

/// [`stale_nsh_core`] for the workspace at `workspace`, `None` when Cargo
/// cannot describe it.
fn workspace_stale_nsh_core(workspace: &Path) -> Option<String> {
    let mut cmd = Command::new(cargo());
    cmd.current_dir(workspace)
        .args(["metadata", "--format-version", "1", "--offline"]);
    if workspace.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    let output = cmd
        .arg("--manifest-path")
        .arg(workspace.join("Cargo.toml"))
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let metadata = serde_json::from_slice(&output.stdout).ok()?;
    stale_nsh_core(&metadata, env!("CARGO_PKG_VERSION"))
}

/// The packages in `metadata` (an nshm the app depends on, transitively)
/// that require an nsh-core this NSH (`version`) is not: Cargo would build
/// both and fail minutes later on mismatched types. `None` when every
/// requirement accepts this NSH; a nightly counts as its release.
fn stale_nsh_core(metadata: &serde_json::Value, version: &str) -> Option<String> {
    let mut version = semver::Version::parse(version).ok()?;
    version.pre = semver::Prerelease::EMPTY;
    // A requirement that rejects this nsh but accepts a later release of it
    // (a patch or a minor up, same major) is one upgrading this nsh fixes
    // (`nsh upgrade`); the rest need the dependencies raised.
    let newer = |parsed: &semver::VersionReq| {
        let mut candidate = version.clone();
        candidate.patch += 1;
        candidate.pre = semver::Prerelease::EMPTY;
        candidate.build = semver::BuildMetadata::EMPTY;
        parsed.matches(&candidate) || {
            candidate.minor += 1;
            candidate.patch = 0;
            parsed.matches(&candidate)
        }
    };
    let mut updateable = false;
    let mut stale: Vec<String> = metadata["packages"]
        .as_array()?
        .iter()
        .filter_map(|package| {
            let req = package["dependencies"].as_array()?.iter().find_map(|d| {
                (d["name"].as_str() == Some("nsh-core") && d["kind"].is_null())
                    .then(|| d["req"].as_str())?
            })?;
            let parsed = semver::VersionReq::parse(req).ok()?;
            (!parsed.matches(&version)).then(|| {
                updateable = updateable || newer(&parsed);
                format!(
                    "  {} {} requires nsh-core {req}",
                    package["name"].as_str().unwrap_or("?"),
                    package["version"].as_str().unwrap_or("?")
                )
            })
        })
        .collect();
    if stale.is_empty() {
        return None;
    }
    stale.sort();
    stale.dedup();
    let mut message = format!(
        "these dependencies are built for another nsh; this is nsh {version}:\n{}\n\
         update them to a release for nsh {}.{} (in nsh.json and Cargo.toml)",
        stale.join("\n"),
        version.major,
        version.minor
    );
    if updateable {
        message.push_str("\nor upgrade this nsh to that release (`nsh upgrade`)");
    } else {
        message.push_str(&format!(
            "\nrun `nsh update` to raise your own crates to nsh {}.{}; other crates need a release of their own for it",
            version.major, version.minor
        ));
    }
    Some(message)
}

/// The nshm in the dependency graph of the package at `manifest`, as
/// `cargo metadata` (with its dependencies) gives it in `metadata`: each
/// with its Cargo id and how errors name it ([`cargo_nshm`]).
fn nshm_in(
    metadata: &serde_json::Value,
    manifest: &Path,
) -> anyhow::Result<Vec<(String, String, AppCrate)>> {
    let packages = metadata["packages"]
        .as_array()
        .context("cargo metadata packages")?;
    let package = |id: &str| packages.iter().find(|p| p["id"] == id);
    let manifest = dunce::canonicalize(manifest)?;
    let root = packages
        .iter()
        .find(|p| {
            p["manifest_path"]
                .as_str()
                .and_then(|m| dunce::canonicalize(m).ok())
                .is_some_and(|m| m == manifest)
        })
        .with_context(|| format!("cargo metadata has no package at {}", manifest.display()))?;
    let root_id = root["id"].as_str().context("cargo metadata package id")?;
    let nodes = metadata["resolve"]["nodes"]
        .as_array()
        .context("cargo metadata dependency graph")?;
    // What the root links: normal dependencies, not dev or build ones.
    let mut reached = vec![root_id];
    let mut next = 0;
    while let Some(id) = reached.get(next).copied() {
        next += 1;
        let deps = nodes
            .iter()
            .find(|n| n["id"] == id)
            .and_then(|n| n["deps"].as_array())
            .into_iter()
            .flatten();
        for dep in deps {
            let normal = dep["dep_kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|k| k["kind"].is_null());
            if let Some(pkg) = dep["pkg"].as_str()
                && normal
                && !reached.contains(&pkg)
            {
                reached.push(pkg);
            }
        }
    }
    let root_name = root["name"].as_str().unwrap_or_default();
    let mut found = Vec::new();
    for id in &reached[1..] {
        let p = package(id).with_context(|| format!("cargo metadata has no package {id}"))?;
        let name = p["name"].as_str().context("cargo metadata package name")?;
        // `#[native_module]` expands to `::nsh_core::…`: an nshm depends on
        // nsh-core itself.
        let on_core = p["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|d| d["name"] == "nsh-core" && d["kind"].is_null());
        if NSH_CRATES.contains(&name) || !on_core {
            continue;
        }
        let dir = Path::new(
            p["manifest_path"]
                .as_str()
                .context("cargo metadata manifest")?,
        )
        .parent()
        .context("cargo metadata manifest directory")?;
        let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
        if specifier_of(&dir).is_none() {
            continue;
        }
        let version = p["version"].as_str().unwrap_or_default();
        let link = Link::Cargo(cargo_source(p)?);
        let mut krate = AppCrate::new(name.to_owned(), dir);
        krate.link = link;
        found.push((
            (*id).to_owned(),
            format!("{name} {version} (a Cargo dependency of {root_name})"),
            krate,
        ));
    }
    Ok(found)
}

/// The keys of a dependency line on the package `p` of `cargo metadata`
/// that take it from where Cargo did: `None` for a directory, its version
/// for a registry (with the registry's index unless it is crates.io), its
/// repository and reference for Git ([`git_keys`]).
fn cargo_source(p: &serde_json::Value) -> anyhow::Result<Option<String>> {
    const CRATES_IO: &[&str] = &[
        "registry+https://github.com/rust-lang/crates.io-index",
        "sparse+https://index.crates.io/",
    ];
    let Some(source) = p["source"].as_str() else {
        return Ok(None);
    };
    let version = p["version"].as_str().context("cargo metadata version")?;
    if let Some(git) = source.strip_prefix("git+") {
        return Ok(Some(git_keys(git)));
    }
    if CRATES_IO.contains(&source) {
        return Ok(Some(format!("version = {version:?}")));
    }
    let index = source
        .strip_prefix("registry+")
        .or(source.starts_with("sparse+").then_some(source))
        .with_context(|| {
            format!(
                "{} comes from {source}, a source nsh cannot link",
                p["name"].as_str().unwrap_or_default()
            )
        })?;
    Ok(Some(format!(
        "version = {version:?}, registry-index = {index:?}"
    )))
}

/// `git = "<url>"` and the reference (`, branch = "main"`) of the Git
/// source `<url>?<query>#<commit>` of `cargo metadata` (after `git+`): the
/// one source Cargo takes the app's dependency from, so a generated
/// dependency with these keys shares its package.
fn git_keys(source: &str) -> String {
    let source = source.split('#').next().unwrap_or(source);
    let (url, query) = source.split_once('?').unwrap_or((source, ""));
    let reference = query
        .split_once('=')
        .map(|(key, value)| format!(", {key} = {value:?}"))
        .unwrap_or_default();
    format!("git = {url:?}{reference}")
}

/// The crates `listed` (those `nsh.json` lists, each with how it names
/// it: `"rust"`'s, then `"dependencies"`'s, whose names are `installed`),
/// with the nshm `found` in their Cargo dependencies after them
/// ([`cargo_nshm`]), checked together ([`check_crates`]). One `nsh.json`
/// lists as well is linked once, as `nsh.json` lists it: the same
/// directory, or an nshm of `"dependencies"` by its package, to whose
/// installed copy the generated workspace sends the app's Cargo dependency
/// ([`RustApp::write_workspace_manifest`]).
fn with_found(
    mut listed: Vec<(String, AppCrate)>,
    installed: &[String],
    found: Vec<(String, AppCrate)>,
) -> anyhow::Result<Vec<AppCrate>> {
    let found: Vec<_> = found
        .into_iter()
        .filter(|(_, c)| {
            !listed.iter().any(|(_, l)| l.dir == c.dir) && !installed.contains(&c.name())
        })
        .collect();
    listed.extend(found);
    check_crates(&listed)?;
    Ok(listed.into_iter().map(|(_, c)| c).collect())
}

/// The directories of the app's Rust code: those of `crates` and of the
/// local crates they depend on by path, transitively, except nsh's own (in
/// the checkout `source`).
fn watched(crates: &[AppCrate], source: Option<&Path>) -> Vec<PathBuf> {
    let source = source.map(|s| dunce::canonicalize(s).unwrap_or_else(|_| s.to_owned()));
    let mut dirs: Vec<PathBuf> = crates.iter().map(|c| c.dir.clone()).collect();
    let mut next = 0;
    while let Some(dir) = dirs.get(next) {
        next += 1;
        for dep in path_dependencies(dir) {
            if let Ok(dep) = dunce::canonicalize(dep)
                && !source.as_ref().is_some_and(|s| dep.starts_with(s))
                && !dirs.contains(&dep)
            {
                dirs.push(dep);
            }
        }
    }
    dirs
}

/// The directories of the path dependencies (`path = "../shared"`) of the
/// crate in `dir`, those it builds with (`[dependencies]`,
/// `[build-dependencies]`, per target too).
fn path_dependencies(dir: &Path) -> Vec<PathBuf> {
    let Ok(manifest) = fs::read_to_string(dir.join("Cargo.toml")) else {
        return Vec::new();
    };
    toml_tables(&manifest)
        .filter(|(table, _)| {
            table
                .split('.')
                .any(|part| part == "dependencies" || part == "build-dependencies")
        })
        .filter_map(|(_, line)| toml_string(line, "path"))
        .map(|path| dir.join(path))
        .collect()
}

/// The lines of the TOML document `text` outside table headers, with the
/// name of the table each is in (`dependencies`, `dependencies.shared`,
/// `target.'cfg(unix)'.dependencies`), trimmed.
pub(crate) fn toml_tables(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut table = "";
    text.lines().filter_map(move |line| {
        let line = line.trim();
        if line.starts_with('[') {
            table = line.trim_start_matches('[');
            table = table.split(']').next().unwrap_or_default().trim();
            return None;
        }
        Some((table, line))
    })
}

/// The string value of `key` in the TOML `line` (`key = "…"`, also within
/// an inline table: `shared = { path = "../shared" }`).
pub(crate) fn toml_string(line: &str, key: &str) -> Option<String> {
    let mut rest = line;
    while let Some(at) = rest.find(key) {
        let before = rest[..at].trim_end();
        let after = rest[at + key.len()..].trim_start();
        rest = &rest[at + key.len()..];
        if !(before.is_empty() || before.ends_with('{') || before.ends_with(',')) {
            continue;
        }
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let value = &value[1..];
        return Some(value[..value.find(quote)?].to_owned());
    }
    None
}

/// The `"root"` of the app's `config` (its `nsh.json`, in `dir`) with its
/// `"theme"`, `"themeOverrides"`, `"appearance"` and `"statusBar"`.
pub(crate) fn root_config(
    dir: &Path,
    config: &serde_json::Value,
    workspace: &Path,
    target: Option<nsh_core::platform::Os>,
) -> anyhow::Result<RootConfig> {
    let component = config
        .get("root")
        .and_then(|r| r.as_str())
        .context("nsh.json: \"root\" is the path of the app's root component in its crate")?
        .trim()
        .to_owned();
    let ident = |s: &str| {
        s.chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
            && s.chars().all(|c| c.is_alphanumeric() || c == '_')
    };
    if !component.split("::").all(ident) {
        bail!("nsh.json: \"root\": {component:?} is not a Rust path (`App`, `shell::Gallery`)");
    }
    let appearance = match config.get("appearance").and_then(|a| a.as_str()) {
        None | Some("system") => None,
        Some(a @ ("light" | "dark")) => Some(a.to_owned()),
        Some(other) => {
            crate::ui::warn(format_args!(
                "nsh.json: appearance: {other:?} is not \"light\", \"dark\" or \"system\", ignored (one of a newer NSH, or a typo)"
            ));
            None
        }
    };
    let status_bar = match config.get("statusBar") {
        None => None,
        Some(v) => {
            let (_, ignored) = nsh_core::StatusBarSetting::from_json_lenient(v);
            for what in ignored {
                crate::ui::warn(format_args!(
                    "nsh.json: statusBar: {what}, ignored (one of a newer NSH, or a typo)"
                ));
            }
            Some(v.to_string())
        }
    };
    let mut url_schemes = match config.get("schemes") {
        None => Vec::new(),
        Some(v) => {
            let (schemes, ignored) = nsh_core::url_scheme::schemes_from_json_lenient(v);
            for what in ignored {
                crate::ui::warn(format_args!(
                    "nsh.json: {what}, ignored (one of a newer NSH, or a typo)"
                ));
            }
            schemes
        }
    };
    // The files it opens come as `file:` URLs (`nsh_core::file_type`).
    if nsh_core::file_type::declares_file_types(config) {
        url_schemes.push(nsh_core::file_type::FILE_SCHEME.to_owned());
    }
    let links = match config.get("links") {
        None => None,
        Some(v) => {
            let (links, ignored) = nsh_core::url_scheme::AppLinks::from_json_lenient(
                &serde_json::json!({ "links": v }),
            );
            for what in ignored {
                crate::ui::warn(format_args!(
                    "nsh.json: {what}, ignored (one of a newer NSH, or a typo)"
                ));
            }
            (!links.web().is_empty()).then(|| links.to_json().to_string())
        }
    };
    let window = match config.get("window") {
        None => None,
        Some(v) => {
            nsh_core::desktop::MainWindowOptions::from_json(v)
                .map_err(|e| anyhow::anyhow!("nsh.json: window: {e}"))?;
            Some(v.to_string())
        }
    };
    let application = match config.get("application") {
        None => None,
        Some(v) => {
            nsh_core::desktop::ApplicationOptions::from_json(v)
                .map_err(|e| anyhow::anyhow!("nsh.json: application: {e}"))?;
            Some(v.to_string())
        }
    };
    // Read as a TSX app's are (`nsh_bundler::capabilities`): what this NSH
    // does not know is not granted.
    let capabilities = match config.get("capabilities") {
        None => None,
        Some(v) => {
            let (capabilities, dropped) = nsh_core::access::Capabilities::from_json_lenient(v)
                .map_err(|e| anyhow::anyhow!("nsh.json: {e}"))?;
            for what in dropped {
                crate::ui::warn(format_args!(
                    "nsh.json: {what}, not granted (one of a newer NSH, or a typo)"
                ));
            }
            Some(capabilities.to_json().to_string())
        }
    };
    let translations = nsh_i18n::read_translations(dir).map_err(|e| anyhow::anyhow!(e))?;
    let translations = if translations.is_empty() {
        None
    } else {
        let path = workspace.join("translations.json");
        write(&path, &nsh_i18n::translations_json(&translations))?;
        Some(path)
    };
    let package = PACKAGE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let entry = dir.join("nsh.json");
    let android_id = if target == Some(nsh_core::platform::Os::Android) {
        crate::package::configured_id(
            config.get("id").and_then(serde_json::Value::as_str),
            target,
            package.as_ref().and_then(|p| p.id.as_deref()),
        )?
    } else {
        None
    };
    let app_info = app_info_json(dir, config, package, android_id.as_deref())?;
    Ok(RootConfig {
        component,
        appearance,
        app_id: android_id.or_else(|| crate::package::app_id(&entry).ok()),
        status_bar,
        url_schemes,
        links,
        window,
        application,
        capabilities,
        translations,
        app_info,
    })
}

/// What a Rust app's root reports as the app (`appInfo()`'s JSON): in
/// development (`nsh run`, `nsh dev`, `nsh test`) `nsh.json`'s `"id"`,
/// `"name"`, `"version"` and `"build"` (`null` where it gives none), as a
/// TSX app's development build reports them; when this command packages
/// ([`PACKAGE`]: `package`), the package's identity with the defaults the
/// package writers use, and not a development build. The workspace is
/// written again by every command, so a runner never keeps another
/// command's.
fn app_info_json(
    dir: &Path,
    config: &serde_json::Value,
    package: Option<PackageIdentity>,
    android_id: Option<&str>,
) -> anyhow::Result<String> {
    let info = match package {
        Some(identity) => {
            let entry = dir.join("nsh.json");
            let mut app = crate::package::read_config(&entry)?;
            app.id = android_id.map(str::to_owned).or(identity.id).or(app.id);
            app.name = identity.name.or(app.name);
            app.version = identity.version.or(app.version);
            app.build = identity.build.or(app.build);
            let info = crate::build::app_info(&entry, &app);
            serde_json::json!({
                "id": info.id,
                "name": info.name,
                "version": info.version,
                "build": info.build,
                "development": false,
            })
        }
        None => {
            let text = |key: &str| config.get(key).and_then(|v| v.as_str());
            serde_json::json!({
                "id": android_id.or_else(|| text("id")),
                "name": text("name"),
                "version": text("version"),
                "build": config.get("build").and_then(|v| v.as_u64()),
                "development": true,
            })
        }
    };
    Ok(info.to_string())
}

/// nsh's own nshm: released with nsh's crates, at their version. An app
/// asking for one by version takes the one of the nsh it builds with
/// ([`Nsh`]), from where that nsh's crates come.
pub(crate) const OWN_NSHM: &[&str] = &["nsh-extra"];

/// The forks TV builds take (dXn.GpuiTizen's `[patch.crates-io]` set,
/// `docs/dev/tizen.md`): gpui-fast's ten crates from its `tizen-release`
/// branch, and the wgpu crates from wgpu's `v30-tizen`. `wgpu-hal` carries
/// the TV changes; it takes `naga`, `naga-types` and `wgpu-types` from its
/// own repository, so they and the crates built on them come from there
/// too, one copy of each in the graph.
pub(crate) const TIZEN_PATCHES: &[(&str, &str, &str)] = &[
    ("gpui-fast-scheduler", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-macros", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-apple", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-d3d11", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-wgpu", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-macos", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-linux", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-windows", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-web", GPUI_FAST_FORK, "tizen-release"),
    ("gpui-fast-platform", GPUI_FAST_FORK, "tizen-release"),
    ("wgpu-hal", WGPU_FORK, "v30-tizen"),
    ("naga", WGPU_FORK, "v30-tizen"),
    ("naga-types", WGPU_FORK, "v30-tizen"),
    ("wgpu-types", WGPU_FORK, "v30-tizen"),
    ("wgpu-naga-bridge", WGPU_FORK, "v30-tizen"),
    ("wgpu-core", WGPU_FORK, "v30-tizen"),
    ("wgpu-core-deps-apple", WGPU_FORK, "v30-tizen"),
    ("wgpu-core-deps-emscripten", WGPU_FORK, "v30-tizen"),
    ("wgpu-core-deps-wasm", WGPU_FORK, "v30-tizen"),
    (
        "wgpu-core-deps-windows-linux-android",
        WGPU_FORK,
        "v30-tizen",
    ),
    ("wgpu", WGPU_FORK, "v30-tizen"),
];
const GPUI_FAST_FORK: &str = "https://github.com/dXnSix/gpui-fast";
const WGPU_FORK: &str = "https://github.com/dXnSix/wgpu";

/// [`TIZEN_PATCHES`] as `[patch.crates-io]` lines.
fn tizen_patches() -> String {
    TIZEN_PATCHES
        .iter()
        .map(|(name, git, branch)| format!("{name} = {{ git = {git:?}, branch = {branch:?} }}\n"))
        .collect()
}

/// nsh's crates an app's crate may depend on ([`Nsh::of`]; built against a
/// checkout, `[patch.crates-io]` sends them to it).
pub(crate) const NSH_CRATES: &[&str] = &[
    "nsh-macros",
    "nsh-tailwind",
    "nsh-script-sandbox",
    "nsh-core",
    "nsh-base",
    "nsh-package",
    "nsh-js",
    "nsh-engine",
    "nsh-gpu",
    "nsh-testing",
    "nsh-bundler",
    "nsh-dev",
    "nsh-platform-apple",
    "nsh-platform-ios",
    "nsh-platform-android",
    "nsh-platform-linux",
    "nsh-platform-macos",
    "nsh-platform-windows",
    "nsh-platform-web",
    "nsh-platform-gpui",
    "nsh-gpui-host",
    "nsh-platform-tui",
    "nsh-i18n",
    "nsh-updater",
    "nsh-tui-host",
    "nsh-ios-host",
    "nsh-ios-app",
    "nsh-linux-host",
    "nsh-linux-app",
    "nsh-macos-host",
    "nsh-macos-app",
    "nsh-windows-host",
    "nsh-windows-app",
];

/// The dependencies of the app's crate `c` on nsh's crates, as `cargo
/// metadata --no-deps` gives them (`name`, `req`, `path` for one by path),
/// or, when it declares none, the `nsh-core` it takes through another crate
/// ([`nsh_through_dependency`]).
fn nsh_dependencies(c: &AppCrate) -> anyhow::Result<Vec<serde_json::Value>> {
    let manifest = c.dir.join("Cargo.toml");
    let output = Command::new(cargo())
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(&manifest)
        .output()
        .context("run cargo metadata (is Rust installed?)")?;
    if !output.status.success() {
        bail!(
            "nsh.json: \"rust\": cargo cannot read {}:\n{}",
            manifest.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("cargo metadata's output")?;
    let package = metadata["packages"]
        .as_array()
        .and_then(|packages| {
            packages
                .iter()
                .find(|p| p["name"].as_str() == Some(&c.package))
        })
        .with_context(|| format!("cargo metadata has no package {}", c.package))?;
    let mut dependencies: Vec<_> = package["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|dep| {
            dep["name"]
                .as_str()
                .is_some_and(|n| NSH_CRATES.contains(&n))
                // The generated workspace never compiles the app crate's
                // dev-dependencies (write_retargeted skips them too).
                && dep["kind"].as_str() != Some("dev")
        })
        .cloned()
        .collect();
    if dependencies.is_empty() {
        // None declared: the crate may still take nsh through another crate
        // (a framework re-exporting `nsh-core`). Only a crate with
        // dependencies its own build uses can, and only resolving them
        // tells.
        if package["dependencies"]
            .as_array()
            .is_some_and(|deps| deps.iter().any(|dep| dep["kind"].as_str() != Some("dev")))
        {
            let resolved = resolved_metadata(&manifest)?;
            dependencies.extend(nsh_through_dependency(&resolved, &c.package)?);
        }
    } else if dependencies.iter().any(|dep| {
        dep["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("git+"))
    }) {
        // --no-deps reports declarations, not the locked Git checkout or
        // registry dependencies redirected by the app's [patch] tables.
        let resolved = resolved_metadata(&manifest)?;
        resolve_git_dependencies(&mut dependencies, &resolved, &c.package)?;
    }
    Ok(dependencies)
}

/// `cargo metadata` of the crate at `manifest` with its dependencies
/// resolved: the locked Git checkouts and what `[patch]` tables redirect.
fn resolved_metadata(manifest: &Path) -> anyhow::Result<serde_json::Value> {
    let output = Command::new(cargo())
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(manifest)
        .output()
        .context("resolve the app's nsh dependencies")?;
    if !output.status.success() {
        bail!(
            "cargo cannot resolve {}:\n{}",
            manifest.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).context("cargo metadata's resolved output")
}

/// The `nsh-core` the app's crate `package` builds with when it declares no
/// nsh crate itself but depends on one that does (a framework that
/// re-exports nsh): a dependency as [`nsh_dependencies`] gives it (`name`,
/// `req`, `path` and `git` where the resolved crate is, `through` the
/// crate's dependency it comes by), or none when nothing it builds with
/// uses nsh. Development dependencies are not followed: the crate's own
/// build does not use them.
fn nsh_through_dependency(
    metadata: &serde_json::Value,
    package: &str,
) -> anyhow::Result<Option<serde_json::Value>> {
    let packages = metadata["packages"]
        .as_array()
        .context("cargo metadata packages")?;
    let nodes = metadata["resolve"]["nodes"]
        .as_array()
        .context("cargo metadata dependencies")?;
    let app = packages
        .iter()
        .find(|p| p["name"] == package)
        .context("cargo metadata app package")?;
    let built = |edge: &serde_json::Value| {
        edge["dep_kinds"].as_array().is_none_or(|kinds| {
            kinds.is_empty() || kinds.iter().any(|k| k["kind"].as_str() != Some("dev"))
        })
    };
    // Breadth first from the crate's own dependencies, each remembering the
    // one of them it was reached through.
    let mut seen = HashSet::new();
    let mut queue = std::collections::VecDeque::new();
    if let Some(node) = nodes.iter().find(|n| n["id"] == app["id"]) {
        for edge in node["deps"].as_array().into_iter().flatten() {
            if built(edge) {
                queue.push_back((edge["pkg"].clone(), edge["name"].clone()));
            }
        }
    }
    while let Some((id, through)) = queue.pop_front() {
        if !seen.insert(id.to_string()) {
            continue;
        }
        let Some(resolved) = packages.iter().find(|p| p["id"] == id) else {
            continue;
        };
        if resolved["name"] == "nsh-core" {
            let version = resolved["version"].as_str().unwrap_or("*");
            let mut dep = serde_json::json!({
                "name": "nsh-core",
                "req": format!("={version}"),
                "through": through,
            });
            let dir = Path::new(
                resolved["manifest_path"]
                    .as_str()
                    .context("nsh-core's manifest path")?,
            )
            .parent()
            .context("nsh-core's directory")?
            .to_string_lossy()
            .into_owned();
            match resolved["source"].as_str() {
                // By path: no source.
                None => dep["path"] = dir.into(),
                Some(source) => {
                    if let Some(git) = source.strip_prefix("git+") {
                        let url = git.split(['?', '#']).next().context("Git repository URL")?;
                        dep["path"] = dir.into();
                        dep["git"] = url.into();
                        // The locked revision, for [`check_checkout`].
                        if let Some((_, rev)) = git.rsplit_once('#')
                            && rev.len() == 40
                            && rev.bytes().all(|byte| byte.is_ascii_hexdigit())
                        {
                            dep["rev"] = rev.into();
                        }
                    }
                }
            }
            return Ok(Some(dep));
        }
        if let Some(node) = nodes.iter().find(|n| n["id"] == id) {
            for edge in node["deps"].as_array().into_iter().flatten() {
                if built(edge) {
                    queue.push_back((edge["pkg"].clone(), through.clone()));
                }
            }
        }
    }
    Ok(None)
}

/// Replace Git declarations and patched registry declarations with Cargo's
/// resolved checkout, keeping the repository URL for generated patches and
/// the locked revision for [`check_checkout`].
fn resolve_git_dependencies(
    dependencies: &mut [serde_json::Value],
    metadata: &serde_json::Value,
    package: &str,
) -> anyhow::Result<()> {
    let packages = metadata["packages"]
        .as_array()
        .context("cargo metadata packages")?;
    let app = packages
        .iter()
        .find(|p| p["name"] == package)
        .context("cargo metadata app package")?;
    let node = metadata["resolve"]["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["id"] == app["id"]))
        .context("cargo metadata app dependencies")?;
    for dep in dependencies {
        // An edge's `name` is how the app's code names the dependency: its
        // rename, else the package's library name, which need not be the
        // package's (`nsh-platform-android`'s is `nsh`). The package the
        // edge resolves to says which dependency it is; a rename tells
        // apart two dependencies on one package.
        let package = dep["name"].as_str().unwrap_or_default();
        let rename = dep["rename"].as_str().map(|r| r.replace('-', "_"));
        let Some(resolved) = node["deps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|edge| {
                rename
                    .as_deref()
                    .is_none_or(|rename| edge["name"] == rename)
            })
            .find_map(|edge| {
                packages
                    .iter()
                    .find(|p| p["id"] == edge["pkg"] && p["name"] == package)
            })
        else {
            continue;
        };
        if let Some(source) = resolved["source"]
            .as_str()
            .and_then(|s| s.strip_prefix("git+"))
        {
            // `git+<url>?<query>#<commit>`: the commit Cargo locked.
            let (source, revision) = match source.rsplit_once('#') {
                Some((source, revision))
                    if revision.len() == 40
                        && revision.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                {
                    (source, Some(revision))
                }
                _ => (source, None),
            };
            let url = source.split('?').next().context("Git repository URL")?;
            let path = Path::new(
                resolved["manifest_path"]
                    .as_str()
                    .context("Git manifest path")?,
            )
            .parent()
            .context("Git crate directory")?;
            dep["path"] = path.to_string_lossy().as_ref().into();
            dep["git"] = url.into();
            if let Some(revision) = revision {
                dep["rev"] = revision.into();
            }
        }
    }
    Ok(())
}

/// The package in the directory `dir`, as `cargo metadata --no-deps` gives
/// it, with its inherited values resolved.
fn package_metadata(dir: &Path) -> anyhow::Result<serde_json::Value> {
    let manifest = dir.join("Cargo.toml");
    let output = Command::new(cargo())
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(&manifest)
        .output()
        .context("run cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo cannot read {}:\n{}",
            manifest.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("cargo metadata's output")?;
    let path = dunce::canonicalize(&manifest)?;
    metadata["packages"]
        .as_array()
        .and_then(|packages| {
            packages.iter().find(|p| {
                p["manifest_path"]
                    .as_str()
                    .and_then(|m| dunce::canonicalize(m).ok())
                    .is_some_and(|m| m == path)
            })
        })
        .cloned()
        .with_context(|| format!("cargo metadata has no package at {}", manifest.display()))
}

/// Whether the declared dependency `dep` is on nsh's crates.
fn is_nsh(dep: &serde_json::Value) -> bool {
    dep["name"]
        .as_str()
        .is_some_and(|name| NSH_CRATES.contains(&name))
}

/// Whether the app's crates (its nshm among them) declare a crates.io
/// requirement on nsh that the version the workspace takes nsh's crates at
/// does not satisfy: [`VERSION`] from crates.io or a nightly, the
/// checkout's own version built against one. The `[patch.crates-io]` to a
/// checkout or a nightly only replaces a requirement its version meets:
/// an nshm asking for `^0.7` of a 0.8 checkout would otherwise build a
/// second `nsh-core` from crates.io beside it. A direct Git dependency
/// Cargo resolved to a checkout is decided earlier in [`Nsh::of`]; one
/// Cargo did not resolve (an optional dependency no feature enables) is
/// not built.
fn retargeted(crates: &[AppCrate], nsh: &Nsh) -> anyhow::Result<bool> {
    let registry_only = *nsh != Nsh::Registry;
    let this = match nsh.source() {
        Some(checkout) => checkout_version(checkout)?,
        None => VERSION.to_owned(),
    };
    let this = semver::Version::parse(&this).context("nsh's own version")?;
    // nsh's own nshm resolves at the version of the nsh that builds it
    // (`nshm::resolve`). Installed from nsh's repository it is only its
    // crate and the workspace's manifest, which Cargo cannot load alone:
    // the `nsh-core` its `nsh-core.workspace` points at is not there
    // (longbridge/nsh#4142). Such a copy is not read.
    for c in crates
        .iter()
        .filter(|c| !c.is_nsh() && !is_own_nshm_copy(c))
    {
        let package = package_metadata(&c.dir)?;
        let other = package["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|dep| is_nsh(dep) && dep["kind"].as_str() != Some("dev"))
            .filter(|dep| {
                !registry_only
                    || (dep["path"].is_null()
                        && dep["source"]
                            .as_str()
                            .is_none_or(|s| s.starts_with("registry+")))
            })
            .any(|dep| {
                !dep["req"]
                    .as_str()
                    .and_then(|r| semver::VersionReq::parse(r).ok())
                    .is_some_and(|r| r.matches(&this))
            });
        if other {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `c` is one of nsh's own nshm ([`OWN_NSHM`]) installed from
/// nsh's repository: its crate beside no `nsh-core` of the same workspace.
fn is_own_nshm_copy(c: &AppCrate) -> bool {
    OWN_NSHM.contains(&c.package.as_str())
        && !c
            .dir
            .with_file_name("nsh-core")
            .join("Cargo.toml")
            .is_file()
}

/// The value of a dependency of a retargeted manifest: `{ … }`, with what
/// the app's manifest says of it, on nsh's crates at this version, and the
/// local crates that use nsh at their retargeted manifests.
fn retargeted_dependency(dep: &serde_json::Value, nsh: &Nsh, local: Option<&Path>) -> String {
    let name = dep["name"].as_str().unwrap_or_default();
    // Only a renamed dependency needs `package`: with it, Cargo names the
    // crate after the key instead of its library, so `nsh-platform-android`
    // (`[lib] name = "nsh"`) would stop being `nsh` (#5281).
    let mut extra = if dep["rename"].is_string() {
        format!(", package = {name:?}")
    } else {
        String::new()
    };
    if dep["uses_default_features"].as_bool() == Some(false) {
        extra.push_str(", default-features = false");
    }
    if dep["optional"].as_bool() == Some(true) {
        extra.push_str(", optional = true");
    }
    if dep["features"].as_array().is_some_and(|f| !f.is_empty()) {
        extra.push_str(&format!(", features = {}", dep["features"]));
    }
    if is_nsh(dep) {
        return nsh.dep(name, &extra);
    }
    if let Some(dir) = local {
        return format!("{{ path = {:?}{extra} }}", dir.to_string_lossy());
    }
    if let Some(path) = dep["path"].as_str() {
        return format!("{{ path = {path:?}{extra} }}");
    }
    if let Some(source) = dep["source"].as_str().and_then(|s| s.strip_prefix("git+")) {
        return format!("{{ {}{extra} }}", git_keys(source));
    }
    let registry = dep["registry"]
        .as_str()
        .map(|r| format!(", registry-index = {r:?}"))
        .unwrap_or_default();
    format!("{{ version = {}{registry}{extra} }}", dep["req"])
}

/// Writes the manifest of the app's crate in `dir` at `<ws>/app-crates/<its
/// package>` and gives that directory: the same package, sources and
/// features, with its nsh dependencies at this version, so an app that asks
/// for another version shares one core with the generated code without its
/// own `Cargo.toml` changing. A local crate it depends on that uses nsh gets
/// one too. Written from `cargo metadata`, so inherited values are resolved.
fn write_retargeted(ws: &Path, dir: &Path, nsh: &Nsh) -> anyhow::Result<PathBuf> {
    let package = package_metadata(dir)?;
    let name = package["name"].as_str().context("package name")?;
    let out = ws.join("app-crates").join(name);
    let targets = package["targets"].as_array().context("package targets")?;
    let kinds = |t: &serde_json::Value, kind: &str| {
        t["kind"]
            .as_array()
            .is_some_and(|k| k.iter().any(|v| v == kind))
    };
    let lib = targets
        .iter()
        .find(|t| {
            ["lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"]
                .iter()
                .any(|kind| kinds(t, kind))
        })
        .with_context(|| format!("{name} has no library"))?;
    let mut text = format!(
        "# Generated by nsh from {}: do not edit.\n[package]\nname = {name:?}\nversion = {}\nedition = {}\n",
        dir.join("Cargo.toml").display(),
        package["version"],
        package["edition"],
    );
    if package["links"].is_string() {
        text.push_str(&format!("links = {}\n", package["links"]));
    }
    match targets.iter().find(|t| kinds(t, "custom-build")) {
        Some(build) => text.push_str(&format!("build = {}\n", build["src_path"])),
        None => text.push_str("build = false\n"),
    }
    text.push_str(&format!(
        "\n[lib]\nname = {}\npath = {}\ncrate-type = {}\n\n[features]\n",
        lib["name"], lib["src_path"], lib["crate_types"],
    ));
    if let Some(features) = package["features"].as_object() {
        for (feature, enables) in features {
            text.push_str(&format!("{feature:?} = {enables}\n"));
        }
    }
    let mut tables = std::collections::BTreeMap::<String, String>::new();
    for dep in package["dependencies"].as_array().into_iter().flatten() {
        let kind = dep["kind"].as_str();
        if kind == Some("dev") {
            continue;
        }
        let local = match dep["path"].as_str() {
            Some(path) if !is_nsh(dep) => {
                let path = Path::new(path);
                let uses_nsh = package_metadata(path)?["dependencies"]
                    .as_array()
                    .is_some_and(|deps| deps.iter().any(is_nsh));
                if uses_nsh {
                    Some(write_retargeted(ws, path, nsh)?)
                } else {
                    None
                }
            }
            _ => None,
        };
        let table = if kind == Some("build") {
            "build-dependencies"
        } else {
            "dependencies"
        };
        let table = match dep["target"].as_str() {
            Some(target) => format!("target.{target:?}.{table}"),
            None => table.to_owned(),
        };
        let key = dep["rename"]
            .as_str()
            .or(dep["name"].as_str())
            .unwrap_or_default();
        tables.entry(table).or_default().push_str(&format!(
            "{key:?} = {}\n",
            retargeted_dependency(dep, nsh, local.as_deref())
        ));
    }
    for (table, lines) in tables {
        text.push_str(&format!("\n[{table}]\n{lines}"));
    }
    write(&out.join("Cargo.toml"), &text)?;
    // Where `assets!` finds the crate's files (`nsh-macros` `assets.rs`).
    write(&out.join("nsh-source-dir"), &dir.to_string_lossy())?;
    Ok(out)
}

/// The `name` of the `[package]` of `manifest`.
pub(crate) fn package_name(manifest: &Path) -> anyhow::Result<String> {
    let text = fs::read_to_string(manifest)
        .with_context(|| format!("nsh.json: \"rust\": no {}", manifest.display()))?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some(value) = line.strip_prefix("name")
            && let Some(value) = value.trim_start().strip_prefix('=')
        {
            return Ok(value.trim().trim_matches('"').to_owned());
        }
    }
    bail!("{}: no [package] name", manifest.display())
}

/// The name of a generated crate and its binary: `nsh-app-<package>-<what>`
/// for one crate (`nsh-app-gallery-native-describe`), and for several the
/// first crate's package and the first 8 hex digits of the SHA-256 of all
/// of them, sorted (`nsh-app-charts-ef5aa537-describe` for `charts` and
/// `storage`). The name stays as short with twelve crates as with two:
/// MSVC's `link.exe` cannot open paths over 260 characters, even with
/// Windows' long paths on, and `target\debug\deps\<name>.exe` is one.
fn bin_name(packages: &[&str], what: &str) -> String {
    match packages {
        [] | [_] => format!("nsh-app-{}-{what}", packages.join("-")),
        [first, ..] => {
            let mut sorted = packages.to_vec();
            sorted.sort_unstable();
            let digest = Sha256::digest(sorted.join("\n"));
            let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
            format!("nsh-app-{first}-{hex}-{what}")
        }
    }
}

/// Writes `path` when its contents differ (Cargo rebuilds on changes).
///
/// The contents go to a file beside `path` first, then renamed over it:
/// another `nsh` building the same app, or the Cargo it runs, reads the
/// former file or the new one, never one cut short.
pub(crate) fn write(path: &Path, contents: &str) -> anyhow::Result<()> {
    if fs::read_to_string(path).is_ok_and(|old| old == contents) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = partial_path(path);
    let renamed = fs::write(&partial, contents).and_then(|()| fs::rename(&partial, path));
    put_in_place(renamed, &partial, path, contents)
        .with_context(|| format!("write {}", path.display()))
}

/// Settles [`write`]'s `partial` once written and renamed over `path`:
/// when that failed, `partial` is removed, and a refusal for permission
/// (on Windows, a rename onto `path` held open without delete sharing,
/// by an editor or a scanner) writes `contents` in place instead, as
/// `write` did before it renamed.
fn put_in_place(
    renamed: std::io::Result<()>,
    partial: &Path,
    path: &Path,
    contents: &str,
) -> std::io::Result<()> {
    let Err(err) = renamed else {
        return Ok(());
    };
    let _ = fs::remove_file(partial);
    // ERROR_SHARING_VIOLATION has no `ErrorKind` of its own.
    let held_open = err.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && err.raw_os_error() == Some(32));
    if held_open {
        fs::write(path, contents)
    } else {
        Err(err)
    }
}

/// How the files [`write`] renames into place end.
pub(crate) const PARTIAL: &str = ".partial";

/// Where [`write`] puts `path`'s new contents: in its directory, so the
/// rename stays on one file system, under a name of this process and
/// call, so two writers never share one, ending in [`PARTIAL`] so no
/// tool reads it as a source (`.rs`, `.toml`, `.d.ts`).
fn partial_path(path: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    path.with_file_name(format!(".{name}.{}-{n}{PARTIAL}", std::process::id()))
}

/// Filename of the simulated entitlements property list written beside
/// `build.rs` for iOS Simulator binaries (`__TEXT,__entitlements`).
const SIMULATOR_ENTITLEMENTS_FILE: &str = "simulator.xcent";

/// Which generated iOS binary package is being linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IosBinary {
    /// Development host (`ios-host`, `CFBundleIdentifier = com.longbridge.nsh.host`).
    Host,
    /// Packaged release runner (`ios-app`, `CFBundleIdentifier = app id`).
    App,
    /// Rust-root app runner (`rust-ios`, `CFBundleIdentifier = app id`).
    RustApp,
}

/// Writes the `build.rs` of the generated package at `dir`: the crates'
/// linker arguments (`[package.metadata.nsh.ios.linkerArgs]`), and when
/// `simulator_entitlements` is true, the `-sectcreate __TEXT __entitlements`
/// linker flags embedding [`SIMULATOR_ENTITLEMENTS_FILE`] in the binary.
///
/// A build script is the only way to add an argument to the link of a binary
/// from outside its own package: Cargo keeps a dependency's
/// `rustc-link-arg` for that dependency's targets, and `target.<triple>`'s
/// `rustflags` would replace the app's own `build.rustflags` and give every
/// crate of the graph a new fingerprint.
fn write_link_args(
    dir: &Path,
    args: &[String],
    simulator_entitlements: bool,
) -> anyhow::Result<()> {
    let mut script = String::from(
        "//! The linker arguments the app's crates declare (`[package.metadata.nsh.ios.linkerArgs]`)\n\
         //! and, for iOS Simulator targets, the simulated entitlements section\n\
         //! (`cargo:rustc-link-arg-bins`).\n\
         fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n",
    );
    if simulator_entitlements {
        script.push_str(&format!(
            "    println!(\"cargo:rerun-if-changed={SIMULATOR_ENTITLEMENTS_FILE}\");\n\
             \x20   let entitlements = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join({SIMULATOR_ENTITLEMENTS_FILE:?});\n\
             \x20   for argument in [\"-Xlinker\", \"-sectcreate\", \"-Xlinker\", \"__TEXT\", \"-Xlinker\", \"__entitlements\", \"-Xlinker\"] {{\n\
             \x20       println!(\"cargo:rustc-link-arg-bins={{argument}}\");\n\
             \x20   }}\n\
             \x20   println!(\"cargo:rustc-link-arg-bins={{}}\", entitlements.display());\n"
        ));
    }
    if !args.is_empty() {
        script.push_str(&format!(
            "    let arguments: &[&str] = &{args:?};\n    for argument in arguments {{\n        \
             println!(\"cargo:rustc-link-arg-bins={{argument}}\");\n    }}\n"
        ));
    }
    script.push_str("}\n");
    write(&dir.join("build.rs"), &script)
}

impl RustApp {
    /// Its binaries' names, after the app ([`bin_name`]), so they do not
    /// clash with the app's own binaries in its `target`.
    fn bin(&self, what: &str) -> String {
        let packages: Vec<&str> = self.crates.iter().map(|c| c.package.as_str()).collect();
        bin_name(&packages, what)
    }

    /// Its crates' packages, for what the steps say they build
    /// (`charts, storage`), counted past two (`4 crates`): a step's line
    /// stays one short line however many crates the app has.
    fn packages(&self) -> String {
        match self.crates.len() {
            0..=2 => {
                let packages: Vec<&str> = self.crates.iter().map(|c| c.package.as_str()).collect();
                packages.join(", ")
            }
            n => format!("{n} crates"),
        }
    }

    /// Whether `path` is part of the app's Rust code (the sources and
    /// manifest of a crate it builds with, and the files of its `assets/`
    /// directory: the crate reads them when it builds), never what its
    /// builds write (a `target/`, or `CARGO_TARGET_DIR` in a crate's
    /// directory) or Cargo's test, example and benchmark directories
    /// (`tests/`, `examples/`, `benches/`).
    pub(crate) fn is_rust(&self, path: &Path) -> bool {
        self.is_rust_in(path, self.target_dir().ok().as_deref())
    }

    /// [`Self::is_rust`] with the builds in `target`.
    fn is_rust_in(&self, path: &Path, target: Option<&Path>) -> bool {
        if let Some(target) = target
            && (path.starts_with(target)
                || fs::canonicalize(target).is_ok_and(|t| path.starts_with(t)))
        {
            return false;
        }
        self.watched.iter().any(|dir| {
            let Ok(rest) = path.strip_prefix(dir) else {
                return false;
            };
            !rest
                .components()
                .any(|c| crate::dev::is_ignored_watch_component(c.as_os_str()))
                && !rest.starts_with("tests")
                && !rest.starts_with("examples")
                && !rest.starts_with("benches")
                && !crate::dev::in_nested_checkout(dir, path)
                && (rest.starts_with("assets")
                    || path.extension().is_some_and(|e| e == "rs")
                    || path.file_name().is_some_and(|n| n == "Cargo.toml"))
        })
    }

    /// Its crates: `nsh.json` `"rust"`'s, its nshm, then those they depend
    /// on through Cargo.
    pub(crate) fn crates(&self) -> &[AppCrate] {
        &self.crates
    }

    /// The directories of the app's Rust code (watched in development): its
    /// crates' and those of the local crates they depend on.
    pub(crate) fn watched(&self) -> &[PathBuf] {
        &self.watched
    }

    /// Whether `path` is inside a directory `nsh.json`'s `"watch"` skips:
    /// its edits are not the app's.
    pub(crate) fn in_watch_ignore(&self, path: &Path) -> bool {
        self.watch_ignored.iter().any(|dir| path.starts_with(dir))
    }

    /// Watches the app's Rust code selectively with `watcher`.
    fn watch_with(
        &self,
        watcher: &mut impl notify::Watcher,
        selective: &mut crate::dev::SelectiveRoots,
    ) -> anyhow::Result<()> {
        for dir in &self.watched {
            selective
                .watch_root(watcher, dir)
                .with_context(|| format!("watch {}", dir.display()))?;
        }
        Ok(())
    }

    fn build_watch_filter(&self) -> crate::dev::WatchFilter {
        let mut ignored = self.watch_ignored.clone();
        if let Ok(target) = self.target_dir() {
            ignored.push(target);
        }
        crate::dev::WatchFilter::new(self.watched.iter().cloned(), ignored)
    }

    /// Reports `error` (a build of the code just saved failed) and waits for
    /// the app's Rust code to change again.
    pub(crate) fn wait_after(&self, error: &anyhow::Error) -> anyhow::Result<()> {
        ui::report(error);
        ui::detail(ui::dim("fix the code and save: nsh builds it again"));
        let (tx, rx) = std::sync::mpsc::channel();
        let filter = self.build_watch_filter();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(mut event) = event
                    && filter.should_keep_event(&mut event)
                {
                    let _ = tx.send(event);
                }
            })?;
        let mut selective = crate::dev::SelectiveRoots::new(self.watch_ignored.clone());
        self.watch_with(&mut watcher, &mut selective)?;
        loop {
            if ui::stop_requested() {
                return Ok(());
            }
            let event = match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(event) => event,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("stopped watching the app's Rust code");
                }
            };
            let discovered = selective.absorb_new_subdirs(&mut watcher, &event.paths);
            // Reads (inotify reports them) change nothing.
            if !matches!(event.kind, notify::EventKind::Access(_))
                && event
                    .paths
                    .iter()
                    .chain(discovered.iter())
                    .any(|p| self.is_rust(p) && !self.in_watch_ignore(p))
            {
                // Editors save in several writes: let them settle.
                std::thread::sleep(std::time::Duration::from_millis(100));
                while rx.try_recv().is_ok() {}
                return Ok(());
            }
        }
    }

    /// What the steps say they build: `the Rust crate charts`, `the Rust
    /// crates charts, storage`, `4 Rust crates`.
    fn crates_what(&self) -> String {
        match self.crates.as_slice() {
            [one] => format!("the Rust crate {}", one.package),
            [_, _] => format!("the Rust crates {}", self.packages()),
            crates => format!("{} Rust crates", crates.len()),
        }
    }

    /// Builds what the session starts again with after a change to the
    /// app's Rust code, while the running hosts stay up: the program that
    /// describes the app and the hosts this command built. The restart
    /// that follows finds them built. A failing build returns its error.
    pub(crate) fn prebuild(&self) -> anyhow::Result<()> {
        struct Prebuilding;
        impl Drop for Prebuilding {
            fn drop(&mut self) {
                PREBUILDING.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
        PREBUILDING.store(true, std::sync::atomic::Ordering::Relaxed);
        let _prebuilding = Prebuilding;
        crate::module_meta::clear_cache();
        self.describe()?;
        let runtimes = RUNTIMES.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (platform, runner, triple) in runtimes {
            self.runtime(platform, runner, triple.as_deref())?;
        }
        Ok(())
    }

    /// The UI sets of the app's crates, in `nsh.json`'s order, and how a web
    /// runtime made for a TSX app links each ([`SetSplit`]), as their
    /// describe program says (built first: Cargo builds it again when the
    /// app's Rust code changed). Its output is kept in
    /// `.nsh/rust/description.json`, with the program's size and time, until
    /// the program changes. In a design tool's optimized run it builds with
    /// the development host, in one `cargo build` with [`DESIGN_PROFILE`]
    /// ([`DESIGN_HOST`]).
    pub(crate) fn describe(&self) -> anyhow::Result<(Vec<SetDescription>, Vec<SetSplit>)> {
        let what = self.crates_what();
        let design = design_host().and_then(|platform| {
            design_mode_host(platform).map(|host| (platform.host(false), self.bin(host)))
        });
        let (profile, extra, building) = match &design {
            Some((host_what, host)) => (
                Profile::Design,
                vec!["-p", host.as_str()],
                format!("{what} with {host_what} (design build)"),
            ),
            None => (
                if self.describe_profile().is_some() {
                    Profile::Describe
                } else {
                    Profile::Dev
                },
                Vec::new(),
                what.clone(),
            ),
        };
        let program = self.build(
            &self.workspace,
            &self.bin("describe"),
            None,
            profile,
            &extra,
            &building,
        )?;
        let cache = self.workspace.join("description.json");
        let stamp = stamp(&program)?;
        let cached = fs::read_to_string(&cache).ok().and_then(|text| {
            let cached: serde_json::Value = serde_json::from_str(&text).ok()?;
            (cached["stamp"].as_str()? == stamp)
                .then(|| cached["description"].as_str().map(str::to_owned))?
        });
        let text = match cached {
            Some(text) => text,
            None => {
                let output = Command::new(&program)
                    .output()
                    .with_context(|| format!("run {}", program.display()))?;
                if !output.status.success() {
                    return Err(ui::failure(
                        format!("describing {what} failed ({})", output.status),
                        String::from_utf8_lossy(&output.stderr),
                    ));
                }
                // What failed making a set of its parts (a panic): `-v`
                // shows it.
                for line in String::from_utf8_lossy(&output.stderr).lines() {
                    ui::debug(line);
                }
                let text = String::from_utf8(output.stdout)
                    .with_context(|| format!("the description of {what} is not UTF-8"))?;
                write(
                    &cache,
                    &serde_json::json!({ "stamp": stamp, "description": text }).to_string(),
                )?;
                text
            }
        };
        let (sets, mut splits) = read_description(&text, &self.crates, &what)?;
        for (set, split) in sets.iter().zip(&mut splits) {
            let krate = &self.crates[set.entry];
            split.foreign = self.shared
                || !krate.is_listed()
                || self
                    .modules
                    .iter()
                    .any(|(_, _, copy)| krate.dir.starts_with(copy));
        }
        Ok((sets, splits))
    }

    /// The profile the describing program builds with. A command that
    /// also builds a host, debug runner or headless runner of this machine
    /// with `dev` keeps `dev` (`None`): they share one build
    /// ([`Self::unify_features`]). Every other command (`nsh package`,
    /// whose release runners build with [`RUNNER_PROFILE`], `nsh build`,
    /// `nsh check`, `nsh publish`, development sessions for another target,
    /// `nsh dev --server-only`) gains nothing from `dev`'s optimized
    /// dependencies and debug info: it builds with [`DESCRIBE_PROFILE`],
    /// smaller, and as fast after an edit.
    fn describe_profile(&self) -> Option<&'static str> {
        (!self.unify).then_some(DESCRIBE_PROFILE)
    }

    /// The app's headless runner (`nsh test`), built for this machine.
    pub(crate) fn test_runner(&self) -> anyhow::Result<PathBuf> {
        self.build(
            &self.workspace,
            &self.bin("test"),
            None,
            Profile::Dev,
            &[],
            &format!("the headless runner of {}", self.packages()),
        )
    }

    /// Writes the release runners' crates again (`<os>-app`), after
    /// [`set_runner_parts`] chose the parts of `nsh/base` they register:
    /// the workspace of an app with crates is written before `nsh package`
    /// knows what its bundle imports.
    pub(crate) fn write_release_runners(&self) -> anyhow::Result<()> {
        for (dir, lib) in [
            ("ios-app", "nsh-ios-app"),
            ("linux-app", "nsh-linux-app"),
            ("macos-app", "nsh-macos-app"),
            ("windows-app", "nsh-windows-app"),
        ] {
            self.write_host(&self.workspace, dir, lib, "release runner", true)?;
        }
        Ok(())
    }

    /// The generated workspace.
    fn write_workspace(&self) -> anyhow::Result<()> {
        let ws = &self.workspace;
        let web_dev = self.web_dev_profile();
        let runner_packages = runner_package_profiles();
        // A Rust app's runners too (`nsh.json` "root"), only then: they
        // name its root component.
        let rust = if self.root.is_some() {
            ", \"rust-linux\", \"rust-macos\", \"rust-windows\", \"rust-ios\", \"rust-android\", \"rust-web\", \"rust-app\""
        } else {
            ""
        };
        let dylib = design_dylib_enabled();
        let dylib_member = if dylib { ", \"design-dylib\"" } else { "" };
        self.write_workspace_manifest(
            ws,
            &format!("# Generated by nsh for the app's Rust crate (nsh.json \"rust\"): do not edit.\n\
             [workspace]
resolver = \"3\"
members = [\"hack\", \"describe\", \"test\", \"ios-host\", \"ios-app\", \"macos-host\", \"macos-app\", \"linux-host\", \"linux-app\", \"windows-host\", \"windows-app\", \"android\", \"web\"{rust}{dylib_member}]
# GPUI's and the terminal's hosts are workspaces of their own, written when
# they are built (`RustApp::gpui_workspace`, `RustApp::tui_workspace`): other
# builds never resolve their crates.
exclude = [\"gpui\", \"tui\"]

# The web runtime, as nsh builds its own (nsh's `Cargo.toml`): for size.
# Leave build scripts and proc-macro dylibs unstripped: stripping host
# proc-macro dylibs on newer Xcode toolchains can misalign their LINKEDIT
# string table and fail to load at compile time.
[profile.web]
inherits = \"release\"
opt-level = \"z\"
lto = \"fat\"
codegen-units = 1
strip = true
panic = \"abort\"
# Its build scripts and proc-macros keep their symbols: a profile's `strip`
# reaches them too unless `build-override` says otherwise, and on macOS the
# `rust-objcopy` of older toolchains an app may pin (nightly-2026-04-16's)
# leaves some proc-macro dylibs with a mis-aligned LINKEDIT string pool that
# rustc cannot load (\"can't find crate\"). They are never shipped, so
# stripping them saves nothing.
[profile.web.build-override]
strip = \"none\"

# The release runners `nsh package` builds: fat LTO over one codegen unit
# (as nsh's `Cargo.toml` builds its own) and no symbol table, for size. A
# profile of their own, so `nsh run --release` keeps building its host
# without LTO and with its symbols. Host proc-macro dylibs and build scripts
# stay unstripped so macOS's linker never produces broken LINKEDIT tables.
[profile.{RUNNER_PROFILE}]
inherits = \"release\"
lto = \"fat\"
codegen-units = 1
strip = true

[profile.{RUNNER_PROFILE}.build-override]
strip = \"none\"
{runner_packages}
# The program that describes the app's sets, when the command builds no
# `dev` program for this machine to share its build with (`nsh package`,
# `nsh build`, `nsh check`, `nsh publish`, development sessions for another
# target, `nsh dev --server-only`): no optimization, debug info or
# incremental cache. It is a fraction of `dev`'s size and rebuilds after
# an edit as fast. It inherits `release`, for which nothing here names a
# package: a profile inheriting `dev` would take `dev`'s package tables
# (optimized dependencies, the app's crates with full debug info). `lto`,
# `codegen-units` and `strip` are pinned (`strip = \"none\"` avoids Cargo's
# automatic `strip = \"debuginfo\"` for `debug = false` and any `strip = true`
# in the app's `release` profile, which wastes link time on this throwaway
# binary and invokes `rust-objcopy` on macOS); other `release` settings in
# the app's Cargo config (`panic`, package tables) still apply, and the
# program depends on none of them. Its assertions stay as in `dev`, so it
# describes the same.
[profile.{DESCRIBE_PROFILE}]
inherits = \"release\"
opt-level = 0
debug = false
strip = \"none\"
debug-assertions = true
overflow-checks = true
lto = false
codegen-units = 256
incremental = false
{web_dev}{DESIGN_PROFILE_TOML}"),
            false,
        )?;
        // What earlier versions of nsh wrote: the app's own command line,
        // the runners of the former `nsh trace`.
        for old in ["cli", "trace", "rust-trace", "tui-host"] {
            let _ = fs::remove_dir_all(ws.join(old));
        }
        if !dylib {
            let _ = fs::remove_dir_all(ws.join("design-dylib"));
        }
        let _ = fs::remove_file(ws.join("app.json"));
        if self.retargeted {
            // One from a registry or Git keeps its source, as the app's
            // crates' retargeted manifests do (`retargeted_dependency`).
            for c in self.crates.iter().filter(|c| !c.is_fetched()) {
                write_retargeted(ws, &c.dir, &self.nsh)?;
            }
        }
        self.write_hack_placeholder(ws)?;
        if dylib {
            self.write_design_dylib(ws)?;
        }
        self.write_describe(ws)?;
        self.write_test(ws)?;
        for (dir, lib, what) in [
            ("ios-host", "nsh-ios-host", "development host"),
            ("ios-app", "nsh-ios-app", "release runner"),
            ("linux-host", "nsh-linux-host", "development host"),
            ("linux-app", "nsh-linux-app", "release runner"),
            ("macos-host", "nsh-macos-host", "development host"),
            ("macos-app", "nsh-macos-app", "release runner"),
            ("windows-host", "nsh-windows-host", "development host"),
            ("windows-app", "nsh-windows-app", "release runner"),
        ] {
            // A release runner's `main.rs` names the parts of `nsh/base` it
            // registers, which `nsh package` chooses after this
            // ([`set_runner_parts`]): an existing one stays as the last
            // package wrote it, and [`Self::host`] writes it before each
            // build. Rewriting it here would move its mtime every package
            // (full sets, then the chosen ones), and Cargo would relink the
            // fat-LTO runner each time (#5362).
            self.write_host(ws, dir, lib, what, !dir.ends_with("-app"))?;
        }
        self.write_web(ws)?;
        if let Some(root) = &self.root {
            self.write_rust_runners(ws, root)?;
        }
        self.write_android(ws, false)?;
        self.follow_nsh_patches(ws);
        self.unify_features(ws);
        Ok(())
    }

    /// Writes `<ws>/android` (`Cargo.toml`, `build.rs`, `lib.rs`). When
    /// `release_stripped` is true (release `nsh package`, never dev or design
    /// hosts), applies `RUNNER_PARTS` and described split sets; otherwise
    /// writes full `self.sets()`.
    fn write_android(&self, ws: &Path, release_stripped: bool) -> anyhow::Result<()> {
        let src = |c: &str| self.nsh.dep(c, "");
        let app = self.dependencies();
        let package = |name: &str| {
            format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n",
                self.bin(name)
            )
        };
        let described = if release_stripped {
            crate::web::described_app_sets()
        } else {
            Vec::new()
        };
        let gates = if release_stripped {
            runner_gates()
        } else {
            None
        };
        let resolved_split = if gates.is_some() {
            self.resolve_split_deps(&described)
        } else {
            std::collections::BTreeMap::new()
        };
        let (sets, whole_crates, split_deps) = match gates.as_deref() {
            Some(gates) => {
                let rs = self.runner_sets_with(gates, &described, &resolved_split);
                (rs.expr, rs.whole_crates, rs.split_deps)
            }
            None => (
                self.sets(),
                self.crates.iter().collect::<Vec<_>>(),
                Vec::new(),
            ),
        };
        let extra_split = if split_deps.is_empty() {
            String::new()
        } else {
            format!("\n{}", split_deps.join("\n"))
        };
        // Its features forward to the platform crate's, with no crate's
        // defaults, so `nsh package` can build the release library with
        // only those the app uses ([`runner_feature_args`]); by default,
        // and for development (`dev`), all of them.
        let all = runner_features("nsh-platform-android");
        let forward: String = all
            .iter()
            .map(|f| format!("{f} = [\"nsh-platform-android/{f}\"]\n"))
            .collect();
        let default = all
            .iter()
            .map(|f| format!("{f:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let off = ", default-features = false";
        write(
            &ws.join("android/Cargo.toml"),
            &format!(
                "{}\n[lib]\nname = {:?}\npath = \"lib.rs\"\ncrate-type = [\"cdylib\"]\n\n\
                 [features]\ndefault = [{default}]\ndev = [\"nsh-platform-android/dev\"]\n{forward}\n\
                 [dependencies]\nnsh-core = {}\nnsh-platform-android = {}\nnsh-base = {}\n{app}{extra_split}\n",
                package("android"),
                self.android_lib(false),
                src("nsh-core"),
                self.nsh.dep("nsh-platform-android", off),
                self.nsh.dep("nsh-base", off),
            ),
        )?;
        write(&ws.join("android/build.rs"), ANDROID_BUILD_RS)?;
        let android = "#[cfg(target_os = \"android\")]\n";
        // A Rust app's root, which the development library runs when a
        // test session says so (`nsh test --target android`).
        let root = match &self.root {
            Some(root) => format!(
                "{android}nsh::root!(app_root());\n{}",
                self.root_fn(android, root)
            ),
            None => String::new(),
        };
        write(
            &ws.join("android/lib.rs"),
            &format!(
                "//! The app's `libnsh.so`: the Android runtime with `nsh/base` and the\n//! app's Rust components.\n\n\
                 {android}nsh::ui_sets!({sets});\n{android}nsh::components!(app_components);\n{root}{}{}",
                set_fns(android, &whole_crates),
                self.app_components(android, "nsh", "android"),
            ),
        )
    }

    /// Has the lock of the generated workspace `ws` take nsh's crates from
    /// the patches its manifest has for them ([`crate::nsh_lock`]), when it
    /// has any: built against a checkout, or a nightly with nshm.
    fn follow_nsh_patches(&self, ws: &Path) {
        let patched = self.nsh.source().is_some()
            || matches!(self.nsh, Nsh::Nightly(_)) && !self.modules.is_empty();
        if patched {
            let names: Vec<&str> = NSH_CRATES.iter().chain(OWN_NSHM).copied().collect();
            crate::nsh_lock::follow_patches(ws, &names, VERSION);
        }
    }

    /// The dependency on `<ws>/hack` ([`Self::unify_features`]).
    fn hack_dependency(&self) -> String {
        format!(
            "workspace-hack = {{ package = {:?}, path = \"../hack\" }}",
            self.bin("hack")
        )
    }

    /// Writes `<ws>/hack` with no dependencies, unless it is there under
    /// its current name: the name follows the app's crates ([`bin_name`]),
    /// and one left from before they changed is no package the other
    /// members' `workspace-hack` dependency finds.
    fn write_hack_placeholder(&self, ws: &Path) -> anyhow::Result<()> {
        let current = fs::read_to_string(ws.join("hack/Cargo.toml")).unwrap_or_default();
        let name = format!("\nname = {:?}\n", self.bin("hack"));
        if current.contains(&name) {
            return Ok(());
        }
        self.write_hack(ws, "", "")
    }

    /// Writes `<ws>/hack` with `dependencies`, and `key`, what they were
    /// worked out from ([`Self::hack_key`]), beside it in `hack/.key`.
    ///
    /// The manifest holds no key: an empty hack is the same file whoever
    /// writes it, so `nsh check` and `nsh test` taking turns leave it alone
    /// when the features unified are none. `hack/.key` holds the digest of
    /// the manifest the key was worked out for too, so it names only that
    /// manifest, whatever another `nsh` writes over it meanwhile
    /// ([`Self::hack_is_current`]).
    fn write_hack(&self, ws: &Path, key: &str, dependencies: &str) -> anyhow::Result<()> {
        write(&ws.join("hack/lib.rs"), HACK_LIB_RS)?;
        let contents = format!(
            "# Generated by nsh (`RustApp::unify_features`): do not edit.\n\
             [package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
             [lib]\npath = \"lib.rs\"\n{dependencies}",
            self.bin("hack"),
        );
        write(&ws.join("hack/Cargo.toml"), &contents)?;
        if key.is_empty() {
            return Ok(());
        }
        write(&ws.join(HACK_KEY), &hack_key_line(key, contents.as_bytes()))
    }

    /// Whether `<ws>/hack` is the one worked out for `key`: `hack/.key`
    /// names `key` and the manifest there now.
    fn hack_is_current(ws: &Path, key: &str) -> bool {
        let (Ok(line), Ok(manifest)) = (
            fs::read_to_string(ws.join(HACK_KEY)),
            fs::read(ws.join("hack/Cargo.toml")),
        ) else {
            return false;
        };
        line == hack_key_line(key, &manifest)
    }

    /// Makes the describing program, the headless runner and this
    /// machine's development host build one copy of what they share.
    ///
    /// The CLI builds each with its own `cargo build -p`, and Cargo
    /// unifies features only within one invocation: each program resolved
    /// `nsh-core`, `nsh-base`, their dependencies and the app's crates with
    /// its own features, and built them once per program (#1684). `<ws>/hack`,
    /// which the three depend on, names every package of the describing
    /// program's dependency tree with the features Cargo unifies over the
    /// workspace (`cargo metadata`), as cargo-hakari does, for this
    /// machine's target only. Cargo's `resolver.feature-unification =
    /// "workspace"` will replace it once it is stable.
    ///
    /// Best effort: when Cargo cannot say, or when the workspace's features
    /// would make the describing program build a package it does not build
    /// on its own ([`hack_dependencies`]), the hack stays empty and each
    /// program builds as before. It stays empty too when only the
    /// describing program is built for this machine (`nsh build`, `nsh
    /// check`, a package or a host for another target): it has nothing to
    /// share, and the hack would give it the features of this machine's
    /// hosts and runners. Those that need system libraries only the hosts
    /// use (WebKitGTK for Linux's web views) the hack never names
    /// ([`HOST_ONLY_FEATURES`]): `nsh test` builds without them.
    fn unify_features(&self, ws: &Path) {
        if !self.unify {
            // Written only when it differs: a filled hack, or one under the
            // name of the app's former crates.
            let _ = self.write_hack(ws, "", "");
            return;
        }
        let Some(triple) = crate::runtime::rustc_host(None) else {
            return;
        };
        let key = self.hack_key(ws, &triple);
        if Self::hack_is_current(ws, &key) {
            return;
        }
        // From an empty hack, so a feature only the former hack asked for
        // goes.
        if self.write_hack(ws, "", "").is_err() {
            return;
        }
        // What the describing program builds alone, with the hack empty.
        let Some(own) = describe_packages(ws, &self.bin("describe"), &triple) else {
            return;
        };
        let metadata = Command::new(cargo())
            .args(["metadata", "--format-version", "1", "--filter-platform"])
            .arg(&triple)
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .stderr(std::process::Stdio::null())
            .output();
        let Ok(output) = metadata else { return };
        if !output.status.success() {
            return;
        }
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            return;
        };
        let dependencies = hack_dependencies(
            &metadata,
            &self.bin("describe"),
            &self.bin("hack"),
            &triple,
            &own,
        );
        // Keyed after the hack is in Cargo.lock's terms: the key leaves out
        // the hack's own entry.
        let _ = self.write_hack(ws, &key, &dependencies);
    }

    /// What the hack depends on: the target, the workspace's manifests,
    /// the app's crates' manifests and Cargo.lock without the hack's entry.
    fn hack_key(&self, ws: &Path, triple: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(triple);
        hash.update(env!("CARGO_PKG_VERSION"));
        // How the hack is made: one made before it was checked against the
        // describing program's own packages is made again.
        hash.update("own packages");
        // What the hack leaves out: a hack written before a change to it
        // is written again.
        hash.update(format!("{HOST_ONLY_FEATURES:?}"));
        let mut manifests = vec![ws.join("Cargo.toml")];
        if let Ok(entries) = fs::read_dir(ws) {
            let mut members: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n != "hack"))
                .map(|p| p.join("Cargo.toml"))
                .collect();
            members.sort();
            manifests.extend(members);
        }
        manifests.extend(self.crates.iter().map(|c| c.dir.join("Cargo.toml")));
        for manifest in manifests {
            if let Ok(text) = fs::read(&manifest) {
                hash.update(manifest.to_string_lossy().as_bytes());
                hash.update(&text);
            }
        }
        let lock = fs::read_to_string(ws.join("Cargo.lock")).unwrap_or_default();
        let hack = format!("name = {:?}\n", self.bin("hack"));
        for entry in lock.split("[[package]]\n") {
            if !entry.starts_with(&hack) {
                hash.update(entry);
            }
        }
        crate::hex(&hash.finalize())
    }

    /// Whether one of the app's crates ships an SVG file under its
    /// `assets/` directory, which `asset!`/`assets!` build only with
    /// nsh-core's `svg` feature.
    fn ships_svg(&self) -> bool {
        fn has_svg(dir: &Path) -> bool {
            let Ok(entries) = fs::read_dir(dir) else {
                return false;
            };
            entries.flatten().any(|e| {
                let path = e.path();
                if path.is_dir() {
                    has_svg(&path)
                } else {
                    path.extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("svg"))
                }
            })
        }
        self.crates.iter().any(|c| has_svg(&c.dir.join("assets")))
    }

    /// Writes the crate `<ws>/describe`: the program that describes the
    /// app's UI sets (nsh-core `ui::description`), linking only its crates
    /// and what their registries need, so `nsh` learns of them without
    /// building them into itself.
    fn write_describe(&self, ws: &Path) -> anyhow::Result<()> {
        write(
            &ws.join("describe/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [[bin]]\nname = {:?}\npath = \"main.rs\"\n\n[dependencies]\nnsh-core = {}\n{}\n{}\n",
                self.bin("describe"),
                self.bin("describe"),
                // The sets' declarations make `.nsh/types`; an SVG asset of
                // the app's crates (`assets!`) builds only with `svg`, which
                // no runner's nsh-platform brings into this graph.
                self.nsh.dep(
                    "nsh-core",
                    if self.ships_svg() {
                        ", features = [\"declarations\", \"svg\"]"
                    } else {
                        ", features = [\"declarations\"]"
                    }
                ),
                self.dependencies(),
                self.hack_dependency(),
            ),
        )?;
        let calls: Vec<String> = self.crates.iter().map(set_fn).collect();
        let splits: Vec<String> = self.crates.iter().map(split_fn).collect();
        let mut split_fns = String::new();
        for krate in &self.crates {
            split_fns.push_str(&format!(
                "\n/// The parts of the UI set of the crate {}, if `#[native_module]` split it.\n\
                 fn {}() -> Option<nsh_core::element::description::Split> {{\n    \
                 #[allow(unused_imports)]\n    use {}::*;\n    {SPLIT}()\n}}\n",
                krate.package,
                split_fn(krate),
                krate.name(),
            ));
        }
        split_fns.push_str(&format!(
            "\n// Without the entry: not split.\n\
             #[allow(unused_imports)]\nuse nsh_core::element::__private::native_module_unsplit as {SPLIT};\n"
        ));
        write(
            &ws.join("describe/main.rs"),
            &format!(
                "//! Describes the app's UI sets for `nsh`: one JSON document on standard\n\
                 //! output (nsh-core `ui::description`). A set `#[native_module]` split\n\
                 //! is made both ways, and its parts kept only when it registers the same.\n\n\
                 fn main() {{\n    \
                 println!(\"{{}}\", nsh_core::element::description::describe_split(&[{}], &[{}]));\n}}\n{}{split_fns}{HACK_USE}",
                calls.join(", "),
                splits.join(", "),
                self.app_sets("")
            ),
        )
    }

    /// Writes the crate `<ws>/test`: the app's headless runner (`nsh test`,
    /// `nsh_testing::runner`) with `nsh/base` and the app's sets, and a
    /// Rust app's root. It bundles nothing (`nsh-testing` with `js`, without
    /// `bundle`): `nsh` builds the entries it asks for.
    fn write_test(&self, ws: &Path) -> anyhow::Result<()> {
        write(
            &ws.join("test/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [[bin]]\nname = {:?}\npath = \"main.rs\"\n\n[dependencies]\n\
                 nsh-core = {}\nnsh-testing = {}\nnsh-base = {}\n{}\n{}\n",
                self.bin("test"),
                self.bin("test"),
                self.nsh.dep("nsh-core", ""),
                self.nsh.dep("nsh-testing", ", features = [\"js\"]"),
                self.nsh.dep("nsh-base", ", features = [\"emoji-picker\"]"),
                self.dependencies(),
                self.hack_dependency(),
            ),
        )?;
        let (make_root, root_fn) = match &self.root {
            Some(root) => ("Some(app_root)", self.root_fn("", root)),
            None => ("None", String::new()),
        };
        write(
            &ws.join("test/main.rs"),
            &format!(
                "//! The app's headless runner (`nsh test`): its test files and the apps\n\
                 //! they open, with `nsh/base` and the app's Rust components.\n\n\
                 fn main() -> std::process::ExitCode {{\n    \
                 nsh_testing::runner({}, {make_root})\n}}\n{}{root_fn}{HACK_USE}",
                self.sets(),
                self.app_sets(""),
            ),
        )
    }

    /// Writes a Rust app's runners (`<ws>/rust-<platform>`): the release
    /// runners of the desktops and iOS ([`Self::write_rust_runner`]), the
    /// Android library and the web runtime, each mounting the app's root
    /// with no JS runtime linked (their nsh crates without the feature
    /// `js`).
    fn write_rust_runners(&self, ws: &Path, root: &RootConfig) -> anyhow::Result<()> {
        for dir in ["rust-linux", "rust-macos", "rust-windows", "rust-ios"] {
            self.write_rust_runner(ws, dir, root)?;
        }
        let app = self.dependencies();
        let sets = self.rust_sets();
        let android = "#[cfg(target_os = \"android\")]\n";
        write(
            &ws.join("rust-android/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = {:?}\npath = \"lib.rs\"\ncrate-type = [\"cdylib\"]\n\n\
                 [dependencies]\nnsh-core = {}\nnsh-base = {}\n{app}\n\n\
                 [target.'cfg(target_os = \"android\")'.dependencies]\n\
                 nsh-platform-android = {}\n",
                self.bin("rust-android"),
                self.android_lib(true),
                self.nsh.dep("nsh-core", ""),
                self.nsh.dep("nsh-base", &self.rust_base_keys()),
                self.nsh.dep(
                    "nsh-platform-android",
                    &self.rust_platform_keys("nsh-platform-android")
                ),
            ),
        )?;
        write(
            &ws.join("rust-android/lib.rs"),
            &format!(
                "//! The Rust app's `libnsh.so`: its root, which `AppActivity` runs, with\n\
                 //! `nsh/base` and the app's components; no JS runtime.\n\n\
                 {android}nsh::ui_sets!({sets});\n{android}nsh::components!(app_components);\n{android}nsh::main!(app_root());\n\n\
                 // Off Android it is empty, as nsh-platform-android is.\n\
                 #[cfg(not(target_os = \"android\"))]\nuse nsh_core as _;\n\
                 #[cfg(not(target_os = \"android\"))]\nuse nsh_base as _;\n{}{}{}",
                self.app_sets(android),
                self.app_components(android, "nsh", "android"),
                self.root_fn(android, root),
            ),
        )?;
        write(&ws.join("rust-android/build.rs"), ANDROID_BUILD_RS)?;
        write(
            &ws.join("rust-web/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = {:?}\npath = \"lib.rs\"\ncrate-type = [\"cdylib\"]\n\n\
                 [features]\n# What `nsh package` links the app's runtime from (its relocations kept).\n\
                 linkable = [\"nsh-platform-web/linkable\"]\n\
                 # Loads parts of the app's own UI sets on demand (`lib.rs`).\n\
                 app-parts = [\"nsh-platform-web/rust-app-parts\"]\n\n\
                 [dependencies]\nnsh-core = {}\nnsh-base = {}\n{app}\n\n\
                 [target.'cfg(target_arch = \"wasm32\")'.dependencies]\n\
                 nsh-platform-web = {}\n",
                self.bin("rust-web"),
                self.rust_web_lib(),
                self.nsh.dep("nsh-core", ""),
                self.nsh.dep("nsh-base", HIGHLIGHT),
                self.nsh.dep(
                    "nsh-platform-web",
                    ", default-features = false, features = [\"rust-parts\"]"
                ),
            ),
        )?;
        self.write_rust_app(ws, root)?;
        // Its library waits for the app's description, as the TSX
        // runtime's does ([`Self::write_rust_web_lib`]).
        write(&ws.join("rust-web/build.rs"), WEB_BUILD_RS)
    }

    /// Writes the library of a Rust app's web runtime (`<ws>/rust-web`),
    /// right before it is built: its root and UI sets, `nsh/base`'s core
    /// part and the app's sets as described (`described`,
    /// [`crate::web::described_app_sets`]). A set registered in parts
    /// (`#[native_module]`) is registered by a gate per part
    /// ([`Self::part_gates`]), as in the TSX runtime, which `nsh package`
    /// keeps in the main module or splits off: a component the app makes
    /// only by name (`ComponentElement::by_name`) loads with its part the
    /// first time it is made (`crate::web::rust_on_demand_parts`), which
    /// `ui_set_parts_on_demand` tells the runtime. Any other set is
    /// registered whole, as is one whose only component in a part of its
    /// own is the root, which the app always makes by type.
    ///
    /// Returns whether the runtime has parts to load on demand: it is then
    /// built with the feature `app-parts`, and otherwise links none of what
    /// loads them.
    fn write_rust_web_lib(
        &self,
        ws: &Path,
        described: &[crate::web::AppSet],
    ) -> anyhow::Result<bool> {
        let Some(root) = &self.root else {
            anyhow::bail!("only a Rust app (nsh.json \"root\") has a Rust web runtime");
        };
        let wasm = "#[cfg(target_arch = \"wasm32\")]\n";
        // The parts whose component the app may make only by name: not
        // `__set`, nor the root's ([`root_fn`]: the first crate's).
        let root_name = root.component.rsplit("::").next().unwrap_or_default();
        let on_demand_of = |krate: &AppCrate| -> Vec<&PartDescription> {
            let is_root = self.crates.first().is_some_and(|c| c.dir == krate.dir);
            parts_of(krate, described)
                .iter()
                .filter(|p| !p.set_level && !p.exports.is_empty())
                .filter(|p| !(is_root && p.name == root_name))
                .collect()
        };
        let (whole, parted): (Vec<&AppCrate>, Vec<&AppCrate>) =
            self.crates.iter().partition(|c| on_demand_of(c).is_empty());
        let mut sets = vec![
            "nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part])".to_owned(),
        ];
        sets.extend(whole.iter().map(|c| format!("{}()", set_fn(c))));
        let sets = format!("vec![{}]", sets.join(", "));
        let mut on_demand = String::new();
        let mut gates = String::new();
        for krate in &parted {
            let specifier = specifier_of(&krate.dir).unwrap_or_else(|| krate.name());
            let parts = parts_of(krate, described);
            gates.push_str(&self.part_gates(wasm, krate, &specifier, parts));
            for part in on_demand_of(krate) {
                let gate = crate::web::ui_set_part_gate(&specifier, &part.name);
                for export in &part.exports {
                    on_demand.push_str(&format!("        ({export:?}, {gate:?}),\n"));
                }
            }
        }
        let app_parts = !on_demand.is_empty();
        let register = if !app_parts {
            format!("{wasm}nsh_platform_web::rust_app!({sets}, app_root());\n")
        } else {
            format!(
                "{wasm}nsh_platform_web::rust_app!(rust_web_sets(), app_root());\n\n\
                 /// The UI sets the runtime starts with: `nsh/base`'s core part and the\n\
                 /// app's sets registered whole. The parts of the others register through\n\
                 /// their gates; those of components the app makes only by name load the\n\
                 /// first time one is made.\n\
                 {wasm}fn rust_web_sets() -> Vec<nsh_core::element::Registry> {{\n    \
                 nsh_platform_web::ui_set_parts_on_demand(&[\n{on_demand}    ]);\n    \
                 {sets}\n}}\n"
            )
        };
        write(
            &ws.join("rust-web/lib.rs"),
            &format!(
                "//! The Rust app's web runtime: its root, which `nsh.js` runs, with the\n\
                 //! `nsh/base` and the app's components; no QuickJS. `nsh/base` is its\n\
                 //! core part: the app makes its components by type, which links\n\
                 //! only those it uses.\n\n\
                 {register}{gates}\n\
                 // Off WebAssembly it is empty, as nsh-platform-web is.\n\
                 #[cfg(not(target_arch = \"wasm32\"))]\nuse nsh_core as _;\n\
                 #[cfg(not(target_arch = \"wasm32\"))]\nuse nsh_base as _;\n{}{}",
                set_fns(wasm, &whole),
                self.root_fn(wasm, root),
            ),
        )?;
        Ok(app_parts)
    }

    /// Writes `<ws>/rust-app`: the Rust app's UI sets and root as a library
    /// of no platform, `nsh_rust_app`, for the runners of platforms
    /// implemented outside NSH (`docs/dev/platforms.md`), which depend on it
    /// by path instead of generating this code themselves.
    fn write_rust_app(&self, ws: &Path, root: &RootConfig) -> anyhow::Result<()> {
        write(
            &ws.join("rust-app/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = \"nsh_rust_app\"\npath = \"lib.rs\"\n\n\
                 [dependencies]\nnsh-core = {}\nnsh-base = {}\n{}\n",
                self.bin("rust-app"),
                self.nsh.dep("nsh-core", ""),
                self.nsh.dep("nsh-base", HIGHLIGHT),
                self.dependencies(),
            ),
        )?;
        write(
            &ws.join("rust-app/lib.rs"),
            &format!(
                "//! The Rust app's UI sets and root, on no platform: what the runner of a\n\
                 //! platform implemented outside NSH starts (`docs/dev/platforms.md`).\n\n\
                 /// The UI sets the app serves: `nsh/base`, then the app's crates'.\n\
                 pub fn ui_sets() -> Vec<nsh_core::element::Registry> {{\n    {}\n}}\n\n\
                 /// The app's crates' UI sets without `nsh/base`'s: what a platform that runs\n\
                 /// no TSX serves (their files, such as fonts), so that its module links only\n\
                 /// the base components the app's code uses.\n\
                 pub fn app_ui_sets() -> Vec<nsh_core::element::Registry> {{\n    {}\n}}\n\n\
                 /// The app's root (`nsh.json` `\"root\"`), with its theme, appearance and status bar.\n\
                 pub fn root() -> nsh_core::element::Root {{\n    app_root()\n}}\n{}{}",
                self.sets(),
                self.app_only_sets(),
                self.app_sets(""),
                self.root_fn("", root),
            ),
        )
    }

    /// Writes the crate `<ws>/<dir>` (`rust-linux`, `rust-macos`,
    /// `rust-windows`, `rust-ios`): the platform's release
    /// runner (`nsh-linux-app`, ...) without the feature `js`, whose
    /// `run_rust` mounts the app's root.
    fn write_rust_runner(&self, ws: &Path, dir: &str, root: &RootConfig) -> anyhow::Result<()> {
        let app = self.dependencies();
        let sets = self.rust_sets();
        let (os, lib, platform, exit) = match dir {
            "rust-linux" => (
                "target_os = \"linux\"",
                "nsh-linux-app",
                "nsh-platform-linux",
                true,
            ),
            "rust-macos" => (
                "target_os = \"macos\"",
                "nsh-macos-app",
                "nsh-platform-macos",
                true,
            ),
            "rust-windows" => ("windows", "nsh-windows-app", "nsh-platform-windows", true),
            _ => (
                "target_os = \"ios\"",
                "nsh-ios-app",
                "nsh-platform-ios",
                false,
            ),
        };
        write(
            &ws.join(dir).join("Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [[bin]]\nname = {:?}\npath = \"main.rs\"\n\n\
                 [dependencies]\n{lib} = {}\n\
                 nsh-core = {}\nnsh-base = {}\n{app}\n\n\
                 [target.'cfg({os})'.dependencies]\n{platform} = {}\n",
                self.bin(dir),
                self.bin(dir),
                self.nsh.dep(lib, ", default-features = false"),
                self.nsh.dep("nsh-core", ""),
                self.nsh.dep("nsh-base", &self.rust_base_keys()),
                self.nsh.dep(platform, &self.rust_platform_keys(platform)),
            ),
        )?;
        let lib = lib.replace('-', "_");
        let platform = platform.replace('-', "_");
        let cfg = format!("#[cfg({os})]\n");
        // A windowed program: no console opens with the app.
        let subsystem = if dir == "rust-windows" {
            "\n#![cfg_attr(windows, windows_subsystem = \"windows\")]\n"
        } else {
            ""
        };
        let (ret, tail) = if exit {
            (" -> std::process::ExitCode", "")
        } else {
            ("", ";")
        };
        let (set_components, components_fn) = match components_platform(dir) {
            Some(key) => (
                format!("\n        {platform}::set_components(app_components);"),
                self.app_components(&cfg, &platform, key),
            ),
            None => (String::new(), String::new()),
        };
        write(
            &ws.join(dir).join("main.rs"),
            &format!(
                "//! The Rust app's executable: its root with `nsh/base` and the app's\n\
                 //! components, on {lib}'s runner; no JS runtime.\n{subsystem}\n\
                 fn main(){ret} {{\n    \
                 #[cfg({os})]\n    {{\n        \
                 {platform}::set_ui_sets({sets});{set_components}\n        \
                 {lib}::run_rust(app_root()){tail}\n    }}\n    \
                 #[cfg(not({os}))]\n    {lib}::main(){tail}\n}}\n{}{components_fn}{}",
                self.app_sets(&cfg),
                self.root_fn(&cfg, root),
            ),
        )?;
        // The app's crates' linker arguments and simulator entitlements are
        // written before each build ([`RustApp::build_with`]); leave an
        // existing script in place so repeated builds keep its mtime.
        if dir == "rust-ios" && !ws.join(dir).join("build.rs").exists() {
            write_link_args(&ws.join(dir), &[], false)?;
        }
        Ok(())
    }

    /// Whether one of the app's own crates (`nsh.json` `"rust"` or
    /// `"dependencies"`) depends on `name` ([`declares`]).
    fn declares(&self, name: &str) -> bool {
        self.crates
            .iter()
            .any(|c| c.link == Link::Listed && declares(&c.dir, name))
    }

    /// The keys of a Rust app's runner's dependency on the platform crate
    /// `platform` (#3961): none of its features when the app's crates
    /// depend on it themselves, so the features they turn on (their
    /// defaults, or `default-features = false` and a few) are the
    /// runner's; Cargo adds features, so naming any here would keep them
    /// in every package. An app whose crates do not name it gets all but
    /// `js` ([`rust_app_platform`]).
    fn rust_platform_keys(&self, platform: &str) -> String {
        if self.declares(platform) {
            ", default-features = false".to_owned()
        } else {
            rust_app_platform(platform)
        }
    }

    /// The keys of a Rust app's runner's dependency on `nsh-base`: none of
    /// its features when the app's crates depend on it (theirs are the
    /// runner's, as [`Self::rust_platform_keys`]), else its defaults and
    /// highlighting.
    fn rust_base_keys(&self) -> String {
        if self.declares("nsh-base") {
            ", default-features = false".to_owned()
        } else {
            HIGHLIGHT.to_owned()
        }
    }

    /// The Rust app's web runtime's library name ([`Self::web_lib`]).
    fn rust_web_lib(&self) -> String {
        self.bin("rust-web").replace('-', "_")
    }

    /// The library name of the app's Android library (`rust`: a Rust app's
    /// runner), named after the app as its binaries are, so apps sharing a
    /// target directory (`CARGO_TARGET_DIR`) never take each other's; it is
    /// installed as `libnsh.so`.
    fn android_lib(&self, rust: bool) -> String {
        self.bin(if rust { "rust-android" } else { "android" })
            .replace('-', "_")
    }

    /// Writes the crate `<ws>/web`: the web runtime (`nsh-platform-web`, a
    /// WebAssembly module) with `nsh/base` and the app's set, which
    /// `nsh.js` registers through the module's `nsh_app_init`. Its library
    /// waits for the app's description ([`Self::write_web_lib`]).
    fn write_web(&self, ws: &Path) -> anyhow::Result<()> {
        self.write_web_manifest(ws, &[])?;
        // nsh's `.cargo/config.toml` gives its own web runtime this stack
        // (deep component trees); the app's build does
        // not run under it, so this package passes the link argument.
        write(&ws.join("web/build.rs"), WEB_BUILD_RS)
    }

    fn write_web_manifest(&self, ws: &Path, split_deps: &[String]) -> anyhow::Result<()> {
        let src = |c: &str| self.nsh.dep(c, "");
        let app = self.dependencies();
        let extra = if split_deps.is_empty() {
            String::new()
        } else {
            format!("\n{}", split_deps.join("\n"))
        };
        write(
            &ws.join("web/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = {:?}\npath = \"lib.rs\"\ncrate-type = [\"cdylib\"]\n\n\
                 [features]\n# The runtime of published apps: TSX on the browser's JavaScript engine.\n\
                 browser = [\"nsh-platform-web/browser\"]\n\
                 # The development host's: hot updates, and what `nsh test --target web` asks about.\n\
                 dev = [\"nsh-platform-web/dev\"]\n                 # What `nsh package` links the app's runtime from (its relocations kept).\n\
                 linkable = [\"nsh-platform-web/linkable\"]\n\n\
                 [dependencies]\nnsh-core = {}\nnsh-base = {}\n{app}{extra}\n\n\
                 [target.'cfg(target_arch = \"wasm32\")'.dependencies]\nnsh-platform-web = {}\n",
                self.bin("web"),
                self.web_lib(),
                src("nsh-core"),
                self.nsh.dep("nsh-base", HIGHLIGHT),
                self.nsh
                    .dep("nsh-platform-web", ", default-features = false"),
            ),
        )
    }

    /// Writes the library of the crate `<ws>/web` ([`Self::write_web`]),
    /// right before the runtime is built: its gates come from the app's
    /// sets as described (`described`, [`crate::web::described_app_sets`]),
    /// which a set registered in parts gates part by part
    /// ([`Self::set_gates`]).
    fn write_web_lib(&self, ws: &Path, described: &[crate::web::AppSet]) -> anyhow::Result<()> {
        let resolved_split = self.resolve_split_deps(described);
        self.write_web_lib_with(ws, described, &resolved_split)
    }

    fn write_web_lib_with(
        &self,
        ws: &Path,
        described: &[crate::web::AppSet],
        resolved_split: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let wasm = "#[cfg(target_arch = \"wasm32\")]\n";
        let split_deps: Vec<String> = described
            .iter()
            .filter_map(|s| s.split_package.as_deref())
            .filter_map(|pkg| resolved_split.get(pkg).cloned())
            .collect();
        if !split_deps.is_empty() {
            self.write_web_manifest(ws, &split_deps)?;
        }
        // A Rust app's root too, which the development host's page runs
        // when a test session says so (`nsh test --target web`).
        let (register, sets, root) = match &self.root {
            Some(root) => (
                format!(
                    "{wasm}nsh_platform_web::rust_app!({}, app_root());\n",
                    self.sets()
                ),
                self.app_sets(wasm),
                self.root_fn(wasm, root),
            ),
            // One gate per set (`nsh_ui_set_*`), or per part of a set made
            // of parts, as `nsh/base`'s parts have: `nsh package` keeps
            // those the app imports.
            None => {
                let whole: Vec<&AppCrate> = self
                    .crates
                    .iter()
                    .filter(|c| parts_of(c, described).is_empty())
                    .collect();
                (
                    self.set_gates(wasm, described, resolved_split),
                    set_fns(wasm, &whole),
                    String::new(),
                )
            }
        };
        write(
            &ws.join("web/lib.rs"),
            &format!(
                "//! The app's web runtime: `nsh.wasm` with `nsh/base` and the app's\n//! Rust components.\n\n\
                 {register}{sets}{root}\n\
                 // Off WebAssembly it is empty, as nsh-platform-web is.\n\
                 #[cfg(not(target_arch = \"wasm32\"))]\nuse nsh_core as _;\n\
                 #[cfg(not(target_arch = \"wasm32\"))]\nuse nsh_base as _;\n",
            ),
        )
    }

    /// The profile of the development web runtime (`web-dev`, for
    /// [`WebKind::Dev`](crate::runtime::WebKind::Dev)), which is built again
    /// on every change to the app's Rust code: incremental and without LTO,
    /// so an edit to an app crate rebuilds in well under a second where
    /// `web`'s fat LTO over one codegen unit re-optimizes the whole module.
    /// The app's crates are at `-O1` (what changes), the other crates for
    /// size. It panics
    /// as `web` does (`abort`) and has no debug assertions, so the page
    /// behaves as the published one.
    fn web_dev_profile(&self) -> String {
        let mut profile = String::from(
            "
# The development web runtime (`nsh run --target web`): built again on
# every change to the app's Rust code, so incremental and without LTO; the
# app's crates at -O1, the others for size.
[profile.web-dev]
inherits = \"dev\"
opt-level = 1
debug = false
debug-assertions = false
overflow-checks = false
panic = \"abort\"
[profile.web-dev.package.\"*\"]
opt-level = \"s\"
",
        );
        for c in self.crates.iter().filter(|c| !c.is_fetched()) {
            profile.push_str(&format!(
                "[profile.web-dev.package.{:?}]\nopt-level = 1\n",
                c.package
            ));
        }
        profile
    }

    /// The web runtime's library name (its module is `<name>.wasm`),
    /// after the app as its binaries are ([`Self::bin`]).
    fn web_lib(&self) -> String {
        self.bin("web").replace('-', "_")
    }

    /// The app's web runtime of `kind` (its `nsh.wasm` / `nsh-dev.wasm`, and
    /// nsh's `nsh.js`), built for `wasm32-unknown-unknown`: a release one
    /// with the `web` profile as nsh builds its own (`runtime::web`), a
    /// development one with `web-dev` ([`Self::web_dev_profile`]). Without
    /// `build`, the one built before, if any.
    pub(crate) fn web(
        &self,
        kind: crate::runtime::WebKind,
        build: bool,
    ) -> anyhow::Result<Option<crate::runtime::WebRuntime>> {
        self.web_runtime(kind, build, self.root.is_some())
    }

    /// The web runtime `nsh test --target web` runs the app in: the
    /// development host's, a Rust app's too (with its root, which the page
    /// runs when the test session says so).
    pub(crate) fn test_web(&self) -> anyhow::Result<crate::runtime::WebRuntime> {
        self.web_runtime(crate::runtime::WebKind::Dev, true, false)?
            .context("no web runtime")
    }

    /// [`Self::web`]; `rust`: a Rust app's runtime, with no QuickJS.
    fn web_runtime(
        &self,
        kind: crate::runtime::WebKind,
        build: bool,
        rust: bool,
    ) -> anyhow::Result<Option<crate::runtime::WebRuntime>> {
        const WASM: &str = "wasm32-unknown-unknown";
        let out = self.workspace.join("web-runtime");
        let wasm = out.join(web_runtime_file(kind, rust));
        // The module's wasm-bindgen glue, when the app's crates call JS
        // through wasm-bindgen (`crate::bindgen`).
        let stem = wasm
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("nsh")
            .to_owned();
        let glue = out.join(format!("{stem}-bindgen.js"));
        let mut runtime = crate::runtime::WebRuntime {
            glue: glue.exists().then_some(glue),
            wasm,
            // Use a checkout's JS directly so edits apply. For Cargo dependencies,
            // copy the resolved crate's JS next to the built module below.
            js: match &self.nsh {
                Nsh::Source(source)
                | Nsh::Git {
                    checkout: source, ..
                } => source.join("crates/nsh-platform-web/web/nsh.js"),
                Nsh::Registry | Nsh::Nightly(_) => out.join("nsh.js"),
            },
            syntaxes: crate::runtime::syntaxes_in(&out),
        };
        if !build {
            return Ok((runtime.wasm.exists() && runtime.js.exists()).then_some(runtime));
        }
        let app_parts = if rust {
            self.write_rust_web_lib(&self.workspace, &crate::web::described_app_sets())?
        } else {
            self.write_web_lib(&self.workspace, &crate::web::described_app_sets())?;
            false
        };
        let mut cmd = Command::new(cargo());
        // The C code of the dependencies (zstd) needs an `ar` that knows
        // WebAssembly objects.
        let ar = format!("AR_{}", WASM.replace('-', "_"));
        if env::var_os(&ar).is_none() && env::var_os("AR").is_none() {
            cmd.env(&ar, "llvm-ar");
        }
        // A Rust app's runtime is one: it has no JS, so no hot updates.
        // The published one is linkable, as nsh's own (`runtime::WebKind`):
        // `nsh package` drops the parts and sets the app does not use.
        let mut features: Vec<&str> = match kind {
            crate::runtime::WebKind::Browser if rust => vec!["linkable"],
            _ if rust => vec![],
            crate::runtime::WebKind::Browser => vec!["browser", "linkable"],
            crate::runtime::WebKind::Dev => vec!["dev"],
        };
        // A Rust app with parts of its own sets to load on demand.
        if app_parts {
            features.push("app-parts");
        }
        let features = features.join(",");
        let features: &[&str] = if features.is_empty() {
            &[]
        } else {
            &["--features", &features]
        };
        let (package, artifact) = if rust {
            (
                self.bin("rust-web"),
                format!("{}.wasm", self.rust_web_lib()),
            )
        } else {
            (self.bin("web"), format!("{}.wasm", self.web_lib()))
        };
        let build = Build {
            workspace: &self.workspace,
            package: &package,
            triple: Some(WASM),
            release: false,
            profile: Some(web_profile(kind)),
            extra: features,
            artifact: &artifact,
            what: &format!("the web runtime of {}", self.packages()),
        };
        let built = self.build_with(cmd, &build)?;
        fs::create_dir_all(&out)?;
        // Each kind has its own file (`web_runtime_file`). The development
        // one goes through wasm-bindgen when the app's crates call JS
        // through it; the published one is linkable and kept as it is:
        // `nsh package` splits it first (`web::link`).
        runtime.glue = match kind {
            crate::runtime::WebKind::Browser => {
                crate::bindgen::install_linkable(&built, &out, &stem)?;
                None
            }
            crate::runtime::WebKind::Dev => crate::bindgen::install(&built, &out, &stem)?,
        };
        if self.nsh.source().is_none() {
            let js = self.resolved_crate("nsh-platform-web")?.join("web/nsh.js");
            crate::runtime::copy_browser_host(
                js.parent().context("web runtime has no parent")?,
                &out,
            )?;
            fs::copy(&js, &runtime.js)
                .with_context(|| format!("copy {} to {}", js.display(), runtime.js.display()))?;
        }
        // The syntaxes the module leaves out, as this workspace resolves them.
        runtime.syntaxes = Some(crate::runtime::write_syntaxes(
            &self.workspace.join("Cargo.toml"),
            &out,
        )?);
        Ok(Some(runtime))
    }

    /// Where Cargo resolved nsh's crate `name` at [`VERSION`] for this workspace.
    fn resolved_crate(&self, name: &str) -> anyhow::Result<PathBuf> {
        crate::runtime::package_dir(&self.workspace.join("Cargo.toml"), name, Some(VERSION))
    }

    /// The workspace of the app's GPUI development host
    /// (`<workspace>/gpui`), written when it is built: GPUI pulls in crates
    /// (wry, GStreamer, ...) the other targets never need, and a member of
    /// the main workspace would make every build resolve them. It builds in
    /// the same target directory. GPUI has no release runner: it is the
    /// backend for embedding in GPUI apps.
    fn gpui_workspace(&self) -> anyhow::Result<PathBuf> {
        let ws = self.workspace.join("gpui");
        self.write_workspace_manifest(
            &ws,
            "# Generated by nsh for the app's Rust crate (nsh.json \"rust\"): do not edit.\n\
             [workspace]\nresolver = \"3\"\nmembers = [\"gpui-host\"]\n",
            true,
        )?;
        self.write_host(&ws, "gpui-host", "nsh-gpui-host", "development host", true)?;
        self.follow_nsh_patches(&ws);
        Ok(ws)
    }

    /// The workspace of the app's terminal development host
    /// (`<workspace>/tui`), written when it is built: nsh's crates.io
    /// releases before the terminal backend lack its crates, and a member of
    /// the main workspace would make every build (`nsh check`'s `describe`,
    /// `nsh test`) resolve them. It builds in the same target directory.
    fn tui_workspace(&self) -> anyhow::Result<PathBuf> {
        let ws = self.workspace.join("tui");
        self.write_workspace_manifest(
            &ws,
            "# Generated by nsh for the app's Rust crate (nsh.json \"rust\"): do not edit.\n\
             [workspace]\nresolver = \"3\"\nmembers = [\"tui-host\"]\n",
            false,
        )?;
        self.write_tui_host(&ws)?;
        self.follow_nsh_patches(&ws);
        Ok(ws)
    }

    /// The workspace of the app's Tizen library (`<workspace>/tizen`),
    /// written when it is built, as GPUI's is ([`Self::gpui_workspace`]):
    /// a `cdylib` of `nsh-platform-tizen` (without its feature `entry`) and
    /// the app's crates whose one export is its own `nsh_tizen_main`, which
    /// gives the runtime their UI sets (`nsh::set_ui_sets`) and runs it
    /// (`nsh::main`, or `nsh::run_rust` with a Rust app's root), and the
    /// root manifest's `[patch.crates-io]` lines for the gpui-fast and wgpu
    /// forks TV builds take ([`TIZEN_PATCHES`]).
    pub(crate) fn tizen_workspace(&self) -> anyhow::Result<PathBuf> {
        let ws = self.workspace.join("tizen");
        self.write_workspace_manifest_patched(
            &ws,
            "# Generated by nsh for the app's Rust crate (nsh.json \"rust\"): do not edit.\n\
             [workspace]\nresolver = \"3\"\nmembers = [\"tizen-lib\"]\n\n\
             # As nsh's GPUI workspace builds the TV libraries: for size.\n\
             [profile.release]\nopt-level = 3\nlto = \"fat\"\ncodegen-units = 1\n",
            true,
            &tizen_patches(),
        )?;
        let src = |c: &str| self.nsh.dep(c, "");
        write(
            &ws.join("tizen-lib/Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = {:?}\npath = \"lib.rs\"\ncrate-type = [\"cdylib\"]\n\n\
                 [features]\ndev = [\"nsh-platform-tizen/dev\"]\n\n\
                 [dependencies]\nnsh-core = {}\nnsh-platform-tizen = {}\nnsh-base = {}\n{}\n",
                self.bin("tizen-lib"),
                self.tizen_lib(),
                src("nsh-core"),
                self.nsh
                    .dep("nsh-platform-tizen", ", default-features = false"),
                self.nsh.dep("nsh-base", HIGHLIGHT),
                self.dependencies(),
            ),
        )?;
        let tizen = "#[cfg(target_vendor = \"tizen\")]\n";
        // A Rust app's root: what the library runs instead of a bundle (in
        // development, the dev server's app, when the test session says so).
        let (run, root) = match &self.root {
            Some(root) => (
                "nsh::run_rust(argc, argv, app_root)",
                self.root_fn(tizen, root),
            ),
            None => ("nsh::main(argc, argv)", String::new()),
        };
        write(
            &ws.join("tizen-lib/lib.rs"),
            &format!(
                "//! The app's `libnsh.so` on Samsung TVs: the Tizen runtime with `nsh/base` and\n\
                 //! the app's Rust components.\n\n\
                 // The library's entry is this one; nsh-platform-tizen's own (feature `entry`) stays out.\n\
                 {tizen}const _: () = assert!(\n    !nsh::ENTRY,\n    \
                 \"nsh-platform-tizen's feature `entry` defines nsh_tizen_main too: depend on it with default-features = false\"\n);\n\n\
                 /// The library's one export, the C# host's P/Invoke: the runtime with the app's UI sets.\n\
                 ///\n/// # Safety\n///\n\
                 /// Called by the host with `argc` NUL-terminated strings in `argv`, valid while the app runs.\n\
                 {tizen}#[unsafe(no_mangle)]\n\
                 pub unsafe extern \"C\" fn nsh_tizen_main(\n    \
                 argc: ::core::ffi::c_int,\n    argv: *mut *mut ::core::ffi::c_char,\n\
                 ) -> ::core::ffi::c_int {{\n    \
                 nsh::set_ui_sets({});\n    \
                 // SAFETY: argv as the host passes it, documented above.\n    \
                 unsafe {{ {run} }}\n}}\n{root}{}",
                self.sets(),
                self.app_sets(tizen)
            ),
        )?;
        Ok(ws)
    }

    /// The library name of the app's Tizen library, named after the app as
    /// its Android one is ([`Self::android_lib`]); installed as `libnsh.so`.
    fn tizen_lib(&self) -> String {
        self.bin("tizen-lib").replace('-', "_")
    }

    /// Built against a checkout, the app's crates.io dependencies on nsh are
    /// patched to it: they must resolve to the same core as the generated
    /// hosts, or their component and registry types differ.
    fn write_workspace_manifest(&self, ws: &Path, base: &str, gpui: bool) -> anyhow::Result<()> {
        self.write_workspace_manifest_patched(ws, base, gpui, "")
    }

    /// [`Self::write_workspace_manifest`] with `crates_io`'s lines in its
    /// `[patch.crates-io]` too (the Tizen workspace's forks).
    fn write_workspace_manifest_patched(
        &self,
        ws: &Path,
        base: &str,
        gpui: bool,
        crates_io: &str,
    ) -> anyhow::Result<()> {
        let path = ws.join("Cargo.toml");
        let mut manifest = base.to_owned();
        // Code the app does not write is built at light optimization once:
        // nsh's crates, its nshm and their dependencies compile much faster
        // than `opt-level = 3`, still run briskly, and keep only line tables
        // (a far smaller binary to link and load). Hot runtime crates stay
        // pinned at `opt-level = 3` right below.
        manifest.push_str(
            "\n[profile.dev.package.\"*\"]\nopt-level = 1\ndebug = \"line-tables-only\"\n",
        );
        // A shared build is nobody's code to debug: it is a release build
        // (its development host serves `--release` as well), keeping only
        // line tables, and nothing is kept to build it again faster.
        if self.shared {
            manifest.push_str(
                "\n[profile.dev]\nopt-level = 3\ndebug = \"line-tables-only\"\ndebug-assertions = false\noverflow-checks = false\nincremental = false\n",
            );
        }
        for package in ["quickjs-jit-sys", "taffy", "objc2", "objc2-encode"] {
            manifest.push_str(&format!(
                "\n[profile.dev.package.{package}]\nopt-level = 3\n"
            ));
        }
        // The app's own Rust code stays easy to debug and quick to build
        // again; so do nsh's crates built from a checkout, which change.
        let installed =
            nsh_bundler::nshm::installed_dir().and_then(|d| dunce::canonicalize(d).ok());
        let mut changing: Vec<&str> = self
            .crates
            .iter()
            .filter(|c| !c.is_fetched())
            .filter(|c| !installed.as_ref().is_some_and(|d| c.dir.starts_with(d)))
            .map(|c| c.package.as_str())
            .collect();
        if matches!(self.nsh, Nsh::Source(_)) {
            changing.extend(
                NSH_CRATES
                    .iter()
                    .filter(|name| gpui || !matches!(**name, "nsh-platform-gpui" | "nsh-gpui-host"))
                    .copied(),
            );
            changing.extend(
                self.crates
                    .iter()
                    .filter(|c| c.is_nsh())
                    .map(|c| c.package()),
            );
        }
        for package in changing {
            manifest.push_str(&format!(
                "\n[profile.dev.package.{package:?}]\nopt-level = 0\ndebug = true\n"
            ));
        }
        // The app's crates take its nshm from Git or crates.io (`nsh
        // add`): the installed copies the lock pins, the ones the sets
        // link. One from a directory is that directory already. Retargeted
        // (another nsh), it is its manifest in `app-crates/` the sets link
        // ([`Self::dependencies`]): an nshm depending on another by version
        // then takes that one too, not a second package of the same name.
        // The Tizen workspace's forks (`crates_io`) go first.
        let mut crates_io = crates_io.to_owned();
        let mut git_patches = String::new();
        for (id, package, dir) in &self.modules {
            let dir = self.module_dir(package, dir);
            let line = format!("{package} = {{ path = {:?} }}\n", dir.to_string_lossy());
            match crate::nshm::patch_table(id) {
                Some(None) => crates_io.push_str(&line),
                Some(Some(url)) => git_patches.push_str(&format!("\n[patch.{url:?}]\n{line}")),
                None => {}
            }
        }
        // nsh's crates (and its own nshm) that the app's crates and nshm
        // take from crates.io come from where the hosts take them, so all
        // share one core.
        let nsh_crates = NSH_CRATES
            .iter()
            .chain(OWN_NSHM)
            .filter(|name| gpui || !matches!(**name, "nsh-platform-gpui" | "nsh-gpui-host"));
        if let Some(source) = self.nsh.source() {
            manifest.push_str("\n[patch.crates-io]\n");
            manifest.push_str(&crates_io);
            crates_io.clear();
            let mut patches = String::new();
            for name in
                nsh_crates.filter(|name| nsh_crate(source, name).join("Cargo.toml").is_file())
            {
                patches.push_str(&format!(
                    "{name} = {{ path = {:?} }}\n",
                    nsh_crate(source, name).to_string_lossy()
                ));
            }
            manifest.push_str(&patches);
            if let Nsh::Git { url, .. } = &self.nsh {
                // The app still declares Git dependencies. Redirect those
                // too so its types and the generated hosts share one core.
                manifest.push_str(&format!("\n[patch.{url:?}]\n{patches}"));
            }
        } else if let Nsh::Nightly(_) = &self.nsh
            && !self.modules.is_empty()
        {
            // A Rust nshm from crates.io or Git asks for nsh's crates from
            // crates.io.
            for name in nsh_crates {
                crates_io.push_str(&format!("{name} = {}\n", self.nsh.dep(name, "")));
            }
        }
        if !crates_io.is_empty() {
            manifest.push_str(&format!("\n[patch.crates-io]\n{crates_io}"));
        }
        manifest.push_str(&git_patches);
        write(&path, &manifest)
    }

    /// Writes the crate `<ws>/tui-host`: the terminal development host with
    /// `nsh/base` and the app's sets.
    fn write_tui_host(&self, ws: &Path) -> anyhow::Result<()> {
        let dir = ws.join("tui-host");
        let name = self.bin("tui-host");
        write(
            &dir.join("Cargo.toml"),
            &format!(
                "[package]\nname = {name:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[[bin]]\nname = {name:?}\npath = \"main.rs\"\n\n[dependencies]\nnsh-tui-host = {}\nnsh-platform-tui = {}\nnsh-core = {}\nnsh-base = {}\n{}",
                self.nsh.dep("nsh-tui-host", ""),
                self.nsh.dep("nsh-platform-tui", ""),
                self.nsh.dep("nsh-core", ""),
                self.nsh.dep("nsh-base", HIGHLIGHT),
                self.dependencies(),
            ),
        )?;
        let (root, root_fn) = match &self.root {
            Some(root) => (
                "    options.root = Some(app_root());\n",
                self.root_fn("", root),
            ),
            None => ("", String::new()),
        };
        write(
            &dir.join("main.rs"),
            &format!(
                "//! The terminal development host with the app's UI sets.\nfn main() -> std::io::Result<()> {{\n    let mut options = nsh_platform_tui::AppOptions::default();\n    options.ui_sets = {};\n{root}    nsh_tui_host::main_with_options(options)\n}}\n{}{root_fn}",
                self.sets(),
                self.app_sets(""),
            ),
        )
    }

    /// Writes `<ws>/design-dylib` when `NSH_DESIGN_DYLIB=1` is set: a local
    /// `dylib` crate that dynamically bundles NSH's runtime crates for desktop
    /// development hosts so app-only re-links skip statically re-linking NSH.
    fn write_design_dylib(&self, ws: &Path) -> anyhow::Result<()> {
        let src = |c: &str| self.nsh.dep(c, "");
        let hack = self.hack_dependency();
        write(
            &ws.join("design-dylib/Cargo.toml"),
            &format!(
                "# Generated by nsh (`NSH_DESIGN_DYLIB=1`): do not edit.\n\
                 [package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = \"nsh_design_dylib\"\npath = \"lib.rs\"\ncrate-type = [\"dylib\"]\n\n\
                 [dependencies]\nnsh-core = {}\nnsh-base = {}\n{hack}\n\n\
                 [target.'cfg(target_os = \"windows\")'.dependencies]\nnsh-windows-host = {}\nnsh-platform-windows = {}\n\n\
                 [target.'cfg(target_os = \"macos\")'.dependencies]\nnsh-macos-host = {}\nnsh-platform-macos = {}\n\n\
                 [target.'cfg(target_os = \"linux\")'.dependencies]\nnsh-linux-host = {}\nnsh-platform-linux = {}\n",
                self.bin("design-dylib"),
                src("nsh-core"),
                self.nsh.dep("nsh-base", HIGHLIGHT),
                src("nsh-windows-host"),
                src("nsh-platform-windows"),
                src("nsh-macos-host"),
                src("nsh-platform-macos"),
                self.nsh.dep("nsh-linux-host", ", default-features = false"),
                src("nsh-platform-linux"),
            ),
        )?;
        write(
            &ws.join("design-dylib/lib.rs"),
            "//! Opt-in dynamic runtime wrapper (`NSH_DESIGN_DYLIB=1`).\n\
             #![allow(unused_imports)]\n\
             pub use nsh_base;\n\
             pub use nsh_core;\n\
             #[cfg(target_os = \"windows\")]\n\
             pub use nsh_platform_windows;\n\
             #[cfg(target_os = \"windows\")]\n\
             pub use nsh_windows_host;\n\
             #[cfg(target_os = \"macos\")]\n\
             pub use nsh_platform_macos;\n\
             #[cfg(target_os = \"macos\")]\n\
             pub use nsh_macos_host;\n\
             #[cfg(target_os = \"linux\")]\n\
             pub use nsh_platform_linux;\n\
             #[cfg(target_os = \"linux\")]\n\
             pub use nsh_linux_host;\n",
        )
    }

    /// Writes the crate `<ws>/<dir>`: the development host or release runner
    /// `lib` (`nsh-linux-host`, ...) with `nsh/base` and the app's set.
    /// Without `main`, an existing `main.rs` is kept as it is.
    fn write_host(
        &self,
        ws: &Path,
        dir: &str,
        lib: &str,
        what: &str,
        main: bool,
    ) -> anyhow::Result<()> {
        let release = dir.ends_with("-app");
        let gates = if release { runner_gates() } else { None };
        let described = if gates.is_some() {
            crate::web::described_app_sets()
        } else {
            Vec::new()
        };
        let resolved_split = if gates.is_some() {
            self.resolve_split_deps(&described)
        } else {
            std::collections::BTreeMap::new()
        };
        self.write_host_with(
            ws,
            dir,
            lib,
            what,
            main,
            gates.as_deref(),
            &described,
            &resolved_split,
        )
    }

    /// [`Self::write_host`] with explicit release-runner `gates`, `described`
    /// sets, and resolved split-served Cargo dependency lines (pure and
    /// testable without mutating global state). Development and design hosts
    /// (`!dir.ends_with("-app")`) always ignore `gates` and register full sets.
    #[allow(clippy::too_many_arguments)]
    fn write_host_with(
        &self,
        ws: &Path,
        dir: &str,
        lib: &str,
        what: &str,
        main: bool,
        gates: Option<&[String]>,
        described: &[crate::web::AppSet],
        resolved_split: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let src = |c: &str| self.nsh.dep(c, "");
        let app = self.dependencies();
        // A release runner names its features itself, on its runner library
        // and with no crate's defaults, so `nsh package` can build it with
        // only those the app uses ([`runner_feature_args`]); by default,
        // all of them.
        let release = dir.ends_with("-app");
        let (sets, whole_crates, split_deps) = if release
            && design_host().is_none()
            && let Some(gates) = gates
        {
            let rs = self.runner_sets_with(gates, described, resolved_split);
            (rs.expr, rs.whole_crates, rs.split_deps)
        } else {
            (
                self.sets(),
                self.crates.iter().collect::<Vec<_>>(),
                Vec::new(),
            )
        };
        let extra_split = if split_deps.is_empty() {
            String::new()
        } else {
            format!("\n{}", split_deps.join("\n"))
        };
        let exit = " -> std::process::ExitCode";
        let (os, name, platform, exit) = if dir.starts_with("ios") {
            ("target_os = \"ios\"", "iOS", "nsh-platform-ios", "")
        } else if dir.starts_with("macos") {
            ("target_os = \"macos\"", "macOS", "nsh-platform-macos", exit)
        } else if dir.starts_with("windows") {
            (
                "target_os = \"windows\"",
                "Windows",
                "nsh-platform-windows",
                exit,
            )
        } else if dir.starts_with("gpui") {
            (
                "any(target_os = \"linux\", target_os = \"macos\", windows)",
                "GPUI",
                "nsh-platform-gpui",
                exit,
            )
        } else {
            ("target_os = \"linux\"", "Linux", "nsh-platform-linux", exit)
        };
        // The development hosts share the features of the describing
        // program and the headless runner ([`Self::unify_features`]).
        let (hack, hack_use) = if dir.ends_with("-host") && !dir.starts_with("gpui") {
            (self.hack_dependency(), HACK_USE)
        } else {
            (String::new(), "")
        };
        let use_dylib =
            design_dylib_enabled() && matches!(dir, "windows-host" | "macos-host" | "linux-host");
        let (dylib_dep, dylib_extern) = if use_dylib {
            (
                format!(
                    "\nnsh-design-dylib = {{ package = {:?}, path = \"../design-dylib\" }}",
                    self.bin("design-dylib")
                ),
                "\nextern crate nsh_design_dylib;\n",
            )
        } else {
            (String::new(), "")
        };
        let (lib_dep, base_dep, platform_dep, features) = if release {
            let all = runner_features(platform);
            let forward: String = all
                .iter()
                .map(|f| format!("{f} = [\"{lib}/{f}\"]\n"))
                .collect();
            let default = all
                .iter()
                .map(|f| format!("{f:?}"))
                .collect::<Vec<_>>()
                .join(", ");
            let off = ", default-features = false";
            (
                self.nsh.dep(lib, off),
                self.nsh.dep("nsh-base", off),
                self.nsh.dep(platform, off),
                format!("\n[features]\ndefault = [{default}]\n{forward}"),
            )
        } else {
            // Linux's host has no web views of its own (WebKitGTK, a large
            // system library to build): its build turns them on when the
            // app may make one ([`dev_host_web_view`]).
            let lib_dep = if dir == "linux-host" {
                self.nsh.dep(lib, ", default-features = false")
            } else {
                src(lib)
            };
            (
                lib_dep,
                self.nsh.dep("nsh-base", HIGHLIGHT),
                src(platform),
                String::new(),
            )
        };
        write(
            &ws.join(dir).join("Cargo.toml"),
            &format!(
                "[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [[bin]]\nname = {:?}\npath = \"main.rs\"\n\n[dependencies]\n{lib} = {lib_dep}\nnsh-core = {}\nnsh-base = {base_dep}\n{app}{extra_split}\n{hack}{dylib_dep}\n\
                 [target.'cfg({os})'.dependencies]\n{platform} = {platform_dep}\n{features}",
                self.bin(dir),
                self.bin(dir),
                src("nsh-core"),
            ),
        )?;
        let lib = lib.replace('-', "_");
        let platform = platform.replace('-', "_");
        // A windowed program: no console opens with the app.
        let subsystem = if dir == "windows-app" {
            "\n#![cfg_attr(windows, windows_subsystem = \"windows\")]\n"
        } else {
            ""
        };
        let cfg = format!("#[cfg({os})]\n");
        // A Rust app's development host runs its root when a test session
        // says so (`nsh test --target`): its runners have no dev server.
        let (set_root, root_fn) = match &self.root {
            Some(root) if dir.ends_with("-host") => (
                format!("\n    #[cfg({os})]\n    {platform}::set_root(app_root);"),
                self.root_fn(&cfg, root),
            ),
            _ => (String::new(), String::new()),
        };
        // The desktops' standalone backends and iOS register the app's
        // native components on every view they make.
        let (set_components, components_fn) = match components_platform(dir) {
            Some(key) => (
                format!("\n    #[cfg({os})]\n    {platform}::set_components(app_components);"),
                self.app_components(&cfg, &platform, key),
            ),
            None => (String::new(), String::new()),
        };
        let main_rs = ws.join(dir).join("main.rs");
        if !main && main_rs.exists() {
            return self.write_link_script(ws, dir);
        }
        write(
            &main_rs,
            &format!(
                "//! The {name} {what} with `nsh/base` and the app's Rust components.\n{subsystem}{dylib_extern}\n\
                 fn main(){exit} {{\n    #[cfg({os})]\n    {platform}::set_ui_sets({sets});{set_components}{set_root}\n    {lib}::main()\n}}\n{}{components_fn}{root_fn}{hack_use}",
                set_fns(&cfg, &whole_crates)
            ),
        )?;
        self.write_link_script(ws, dir)
    }

    /// The app's crates' linker arguments and simulator entitlements are
    /// written before each build ([`RustApp::build_with`]); leave an
    /// existing script in place so repeated builds keep its mtime.
    fn write_link_script(&self, ws: &Path, dir: &str) -> anyhow::Result<()> {
        if dir.starts_with("ios") && !ws.join(dir).join("build.rs").exists() {
            write_link_args(&ws.join(dir), &[], false)?;
        }
        Ok(())
    }

    /// The target directory: `CARGO_TARGET_DIR` when it is set, as for any
    /// Cargo build (a directory several checkouts or CI jobs share), else
    /// the app's own `target` (the workspace is `<app>/.nsh/rust`), where its
    /// crates build with `cargo` too.
    pub(crate) fn target_dir(&self) -> anyhow::Result<PathBuf> {
        target_dir(&self.workspace, env::var_os("CARGO_TARGET_DIR"))
    }

    /// `cargo build`s package `package` of the workspace `workspace` (for
    /// `triple`, else the host) with `profile`, the step "building <what>",
    /// and returns its binary (named as the package, with the executable
    /// suffix of this machine when built for it).
    fn build(
        &self,
        workspace: &Path,
        package: &str,
        triple: Option<&str>,
        profile: Profile,
        extra: &[&str],
        what: &str,
    ) -> anyhow::Result<PathBuf> {
        let artifact = format!("{package}{}", crate::runtime::exe_suffix(triple));
        let build = Build {
            workspace,
            package,
            triple,
            release: profile == Profile::Release,
            profile: profile.custom(),
            extra,
            artifact: &artifact,
            what,
        };
        self.build_with(Command::new(cargo()), &build)
    }

    /// The generated iOS binary kind and directory of `package` in `workspace`,
    /// when it is one: the development host, the release runner, or a Rust
    /// app's runner.
    fn ios_binary(&self, workspace: &Path, package: &str) -> Option<(IosBinary, PathBuf)> {
        [
            (IosBinary::Host, "ios-host"),
            (IosBinary::App, "ios-app"),
            (IosBinary::RustApp, "rust-ios"),
        ]
        .into_iter()
        .find(|(_, dir)| self.bin(dir) == package)
        .map(|(kind, dir)| (kind, workspace.join(dir)))
    }

    /// Writes `dir/build.rs` (and, for iOS Simulator triples only,
    /// `dir/simulator.xcent`) for `kind` linked against `triple`.
    ///
    /// Keeping `simulator.xcent` inside the generated member directory lets
    /// `BuiltOnce` hash its exact contents automatically and lets `build.rs`
    /// track it with a portable `cargo:rerun-if-changed=simulator.xcent`.
    fn prepare_ios_link_in(
        &self,
        dir: &Path,
        kind: IosBinary,
        triple: &str,
        package_id: Option<&str>,
        meta: &crate::module_meta::ModuleMeta,
    ) -> anyhow::Result<()> {
        let xcent = dir.join(SIMULATOR_ENTITLEMENTS_FILE);
        if crate::apple::is_ios_simulator_triple(triple) {
            let bundle_id = match kind {
                IosBinary::Host => crate::run::BUNDLE_ID,
                IosBinary::App | IosBinary::RustApp => {
                    package_id.unwrap_or(&self.ios_simulator.app_id)
                }
            };
            let mut raw = self.ios_simulator.entitlements.clone();
            if matches!(kind, IosBinary::App | IosBinary::RustApp) {
                crate::module_meta::under(&mut raw, &meta.ios_entitlements);
            }
            let mut entitlements = crate::apple::entitlements_from_map(&raw, ApplePlatform::Ios)?;
            if matches!(kind, IosBinary::App | IosBinary::RustApp)
                && let Some(links) = &self.ios_simulator.links
            {
                let mut config = crate::package::AppConfig::default();
                config.links = Some(links.clone());
                config.add_links_to_entitlements(&mut entitlements)?;
            }
            let simulated = crate::apple::simulator_entitlements(bundle_id, entitlements)?;
            let mut xml = Vec::new();
            plist::Value::Dictionary(simulated)
                .to_writer_xml(&mut xml)
                .context("encode iOS simulator entitlements")?;
            let xml = String::from_utf8(xml).context("iOS simulator entitlements is UTF-8")?;
            write(&xcent, &xml)?;
            write_link_args(dir, &meta.ios_linker_args, true)?;
        } else {
            let _ = fs::remove_file(&xcent);
            write_link_args(dir, &meta.ios_linker_args, false)?;
        }
        Ok(())
    }

    fn build_with(&self, mut cmd: Command, build: &Build<'_>) -> anyhow::Result<PathBuf> {
        let Build {
            workspace,
            package,
            triple,
            release,
            profile,
            extra,
            artifact,
            what,
        } = *build;
        crate::runtime::cross_build(&mut cmd, triple)?;
        set_deployment_target(&mut cmd, triple, &self.minimums, |name| {
            env::var_os(name).is_some()
        });
        // The crates declare what their frameworks' linkers need (`-ObjC` for
        // a static framework's categories), and iOS Simulator builds embed
        // simulated entitlements (`__TEXT,__entitlements`) for Apple Keychain
        // access: both reach the binary through its generated `build.rs`,
        // which no other package's or platform's build reads.
        if let Some(triple) = triple
            && ApplePlatform::of_triple(Some(triple)) == Some(ApplePlatform::Ios)
            && let Some((kind, dir)) = self.ios_binary(workspace, package)
        {
            let meta =
                crate::module_meta::for_ios_build(&self.workspace.join("Cargo.toml"), triple)?;
            let package_id = PACKAGE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|identity| identity.id.clone());
            self.prepare_ios_link_in(&dir, kind, triple, package_id.as_deref(), &meta)?;
        }
        cmd.arg("build")
            .arg("--manifest-path")
            .arg(workspace.join("Cargo.toml"))
            .args(["-p", package])
            .args(extra)
            .env("CARGO_TARGET_DIR", self.target_dir()?);
        if let Some(triple) = triple {
            cmd.args(["--target", triple]);
            if triple == "wasm32-unknown-unknown" {
                crate::runtime::web_build_flags(&mut cmd);
            }
        }
        if let Some(profile) = profile {
            cmd.args(["--profile", profile]);
        } else if release {
            cmd.arg("--release");
        }
        // Built once with what cannot change since: nothing to ask Cargo.
        let once = BuiltOnce::of(workspace, package, &cmd);
        if let Some(path) = once.as_ref().and_then(BuiltOnce::built) {
            ui::debug(format!("{what}: built already ({})", ui::path(&path)));
            return Ok(path);
        }
        let place = |mut path: PathBuf| {
            if let Some(triple) = triple {
                path.push(triple);
            }
            path.push(match profile {
                Some(profile) => profile,
                None if release => "release",
                None => "debug",
            });
            path.push(artifact);
            path
        };
        // Windows does not let Cargo replace an executable that runs: the
        // development host this session started, which `nsh run` builds
        // anew while it runs. It is moved aside first ([`move_aside`]).
        let aside: Vec<(PathBuf, PathBuf)> = if cfg!(windows) {
            [self.target_dir()?, workspace.join("target")]
                .into_iter()
                .map(place)
                .filter_map(|exe| move_aside(&exe).map(|old| (exe, old)))
                .collect()
        } else {
            Vec::new()
        };
        if let Err(error) = run_workspace_cargo(workspace, &mut cmd, what) {
            put_back(&aside);
            if design_dylib_enabled() && is_windows_symbol_limit_error(&format!("{error:#}")) {
                return Err(error.context(
                    "NSH_DESIGN_DYLIB=1 hit the Windows PE/COFF 65,535 exported-symbols limit; \
                     unset NSH_DESIGN_DYLIB to use static design builds (rust-lld + kache)",
                ));
            }
            // An nshm built for another nsh fails on mismatched types deep
            // in its build: say which one instead.
            if let Some(message) = workspace_stale_nsh_core(workspace) {
                return Err(error.context(message));
            }
            // A development session that ran: a mistake in the code just
            // saved waits for the fix (the command line runs again).
            if RESTARTED.load(std::sync::atomic::Ordering::Relaxed)
                && !PREBUILDING.load(std::sync::atomic::Ordering::Relaxed)
            {
                self.wait_after(&error)?;
                return Err(Restart.into());
            }
            return Err(error);
        }
        for (_, old) in &aside {
            // Gone unless it still runs; the next build tries again.
            let _ = fs::remove_file(old);
        }
        let path = place(self.target_dir()?);
        // A cargo that keeps its own target directory (a wrapper ignoring
        // CARGO_TARGET_DIR) built it elsewhere: Cargo says where, or it is
        // the generated workspace's own `target` (a cargo that always uses
        // `./target`, whatever its metadata reports).
        let path = if path.exists() {
            path
        } else {
            cargo_target_directory(workspace)
                .into_iter()
                .chain([workspace.join("target")])
                .map(place)
                .find(|candidate| candidate.exists())
                .unwrap_or(path)
        };
        if let Some(once) = once {
            once.record(&path);
        }
        Ok(path)
    }

    /// The development host (`runner` false) or release runner of the app,
    /// built for `platform`, for `triple` (`None`: this machine), which is
    /// the platform's own ([`Platform::triple`]) but for a macOS package
    /// for a given processor.
    pub(crate) fn runtime(
        &self,
        platform: Platform,
        runner: bool,
        triple: Option<&str>,
    ) -> anyhow::Result<PathBuf> {
        {
            let mut built = RUNTIMES.lock().unwrap_or_else(|e| e.into_inner());
            let key = (platform, runner, triple.map(str::to_owned));
            if !built.contains(&key) {
                built.push(key);
            }
        }
        // Cargo runs in this directory, so rustup picks its toolchain here.
        let triple = crate::runtime::build_target(platform, triple, None)?;
        if self.root.is_some() {
            return self.rust_runner(platform, runner, triple);
        }
        self.host(platform, runner, triple)
    }

    /// The development host `nsh test --target` runs the app in: a Rust
    /// app's too, built with its root (its runners have no dev server
    /// client), which it runs when the test session says so.
    pub(crate) fn test_host(&self, platform: Platform) -> anyhow::Result<PathBuf> {
        self.host(platform, false, platform.triple())
    }

    /// The development host (`runner` false) or release runner for
    /// `platform` with the app's crates, built for `triple`.
    fn host(
        &self,
        platform: Platform,
        runner: bool,
        triple: Option<&str>,
    ) -> anyhow::Result<PathBuf> {
        let name = match (platform, runner) {
            (Platform::Linux, false) => "linux-host",
            (Platform::Linux, true) => "linux-app",
            (Platform::MacOs, false) => "macos-host",
            (Platform::MacOs, true) => "macos-app",
            (Platform::Windows, false) => "windows-host",
            (Platform::Windows, true) => "windows-app",
            (Platform::Tui, false) => "tui-host",
            (Platform::Tui, true) => {
                anyhow::bail!("terminal packaging needs the terminal release runner")
            }
            (Platform::Gpui, false) => "gpui-host",
            (Platform::Gpui, true) => unreachable!("GPUI apps are embedded, never packaged"),
            (_, false) => "ios-host",
            (_, true) => "ios-app",
        };
        let what = platform.host(runner);
        let platform_crate = match platform {
            Platform::Linux => "nsh-platform-linux",
            Platform::Windows => "nsh-platform-windows",
            Platform::MacOs => "nsh-platform-macos",
            _ => "nsh-platform-ios",
        };
        let trimmed = if runner && !matches!(platform, Platform::Gpui | Platform::Tui) {
            runner_feature_args(platform_crate)
        } else {
            Vec::new()
        };
        let mut trimmed: Vec<&str> = trimmed.iter().map(String::as_str).collect();
        if matches!(platform, Platform::Linux) && !runner {
            trimmed.extend(dev_host_web_view(
                || may_make_web_view(self),
                || !cfg!(target_os = "linux") || crate::runtime::linux_web_views(),
            ));
        }
        let (workspace, features) = match platform {
            Platform::Gpui => (self.gpui_workspace()?, crate::runtime::gpui_features()),
            Platform::Tui => (self.tui_workspace()?, &[][..]),
            _ => (self.workspace.clone(), &trimmed[..]),
        };
        if runner {
            // Its `main.rs` with the parts chosen now ([`Self::write_host`]).
            self.write_host(
                &workspace,
                name,
                &format!("nsh-{name}"),
                "release runner",
                true,
            )?;
        }
        let package = self.bin(name);
        let asked = RELEASE_HOSTS.load(std::sync::atomic::Ordering::Relaxed);
        // A shared workspace's development host is optimized as a release
        // one already (`write_workspace_manifest`): one build serves both.
        let profile = host_profile(
            platform,
            runner,
            asked && !self.shared,
            design_host().is_some(),
        );
        let what = match profile {
            Profile::Design => format!("{what} (design build)"),
            _ if asked && !runner => format!("{what} (release build)"),
            Profile::Release | Profile::Dev | Profile::Runner | Profile::Describe => what,
        };
        let what = format!("{what}{}", crate::runtime::other_triple(platform, triple));
        // With the describing program, as it was built ([`Self::describe`]):
        // the same packages resolve the same features, so nothing they share
        // builds again.
        let describe = self.bin("describe");
        let mut extra = features.to_vec();
        if profile == Profile::Design {
            extra.extend(["-p", describe.as_str()]);
        }
        self.build(&workspace, &package, triple, profile, &extra, &what)
    }

    /// A Rust app's runner for `platform` (`rust-<platform>`): a release
    /// build for packages (`release`), a debug one for `nsh run`. Both run
    /// the app's root with no JS runtime.
    fn rust_runner(
        &self,
        platform: Platform,
        release: bool,
        triple: Option<&str>,
    ) -> anyhow::Result<PathBuf> {
        let dir = match platform {
            Platform::Linux => "rust-linux",
            Platform::MacOs => "rust-macos",
            Platform::Windows => "rust-windows",
            Platform::Tui => return self.host(platform, false, triple),
            Platform::Gpui => unreachable!("a Rust app does not run on GPUI's host"),
            Platform::IphoneOs | Platform::IphoneSimulator | Platform::MacCatalyst => "rust-ios",
        };
        let what = format!(
            "the {} runner of {}{}{}",
            match platform {
                Platform::Linux => "Linux",
                Platform::MacOs => "macOS",
                Platform::Windows => "Windows",
                Platform::Tui | Platform::Gpui => unreachable!(),
                Platform::IphoneOs => "iOS",
                Platform::IphoneSimulator => "iOS simulator",
                Platform::MacCatalyst => "Mac Catalyst",
            },
            self.packages(),
            if release { "" } else { " (debug)" },
            crate::runtime::other_triple(platform, triple)
        );
        let mut features = rust_runner_features(platform, release, || {
            (rust_code_features(self), rust_code_use(self).sound)
        });
        features.extend(
            rust_runner_web_view(platform, || may_make_web_view(self))
                .into_iter()
                .map(str::to_owned),
        );
        let features: Vec<&str> = features.iter().map(String::as_str).collect();
        self.build(
            &self.workspace,
            &self.bin(dir),
            triple,
            if release {
                Profile::Runner
            } else {
                Profile::Dev
            },
            &features,
            &what,
        )
    }

    /// Waits until `stop` returns true (or the user stops the command);
    /// a change to the app's Rust code ends it with [`Restart`] (a Rust
    /// app's `nsh run`: `nsh` builds the app again and runs it anew).
    pub(crate) fn watch(
        &self,
        mut stop: impl FnMut() -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        let filter = self.build_watch_filter();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(mut event) = event
                    && filter.should_keep_event(&mut event)
                {
                    let _ = tx.send(event);
                }
            })?;
        let mut selective = crate::dev::SelectiveRoots::new(self.watch_ignored.clone());
        self.watch_with(&mut watcher, &mut selective)?;
        loop {
            if ui::stop_requested() || stop()? {
                return Ok(());
            }
            let Ok(event) = rx.recv_timeout(std::time::Duration::from_millis(200)) else {
                continue;
            };
            let discovered = selective.absorb_new_subdirs(&mut watcher, &event.paths);
            // Reads (inotify reports them) change nothing.
            if !matches!(event.kind, notify::EventKind::Access(_))
                && event
                    .paths
                    .iter()
                    .chain(discovered.iter())
                    .any(|p| self.is_rust(p) && !self.in_watch_ignore(p))
            {
                return Err(Restart.into());
            }
        }
    }

    /// The Android runtime of the app: the prebuilt runtime's `classes.dex`
    /// with the app's `libnsh.so` for each of `abis` (empty: each ABI of the
    /// prebuilt runtime). `development`: built for a session that rebuilds it
    /// on every change (`nsh run`), which is no release runner.
    pub(crate) fn android(
        &self,
        prebuilt: &Path,
        dev: bool,
        development: bool,
        abis: &[String],
    ) -> anyhow::Result<PathBuf> {
        self.android_runtime(prebuilt, dev, development, self.root.is_some(), abis)
    }

    /// The Android runtime `nsh test --target android` runs the app in: the
    /// development library, a Rust app's too (with its root, which it runs
    /// when the test session says so), for each of `abis` (empty: each ABI
    /// of the prebuilt runtime).
    pub(crate) fn test_android(&self, prebuilt: &Path, abis: &[String]) -> anyhow::Result<PathBuf> {
        self.android_runtime(prebuilt, true, true, false, abis)
    }

    /// The Tizen runtime of the app: the prebuilt runtime's C# host with the
    /// app's `libnsh.so` (`<arch>/`) for each of `archs`, built in its Tizen
    /// workspace ([`Self::tizen_workspace`]) with the target specs of the
    /// `tizen` component, the Tizen 8.0 rootstrap and the Tizen SDK's GCC
    /// toolchain (`tizen::cross_command`), checked as dXn.GpuiTizen checks
    /// the prebuilt runtime (`tizen::symbols`: one export, `nsh_tizen_main`,
    /// and only the imports of the component's `targets/symbols.allow`) and
    /// stripped (`tizen::strip_command`).
    /// It builds against a checkout of nsh: `nsh-platform-tizen` is not on
    /// crates.io (it ships built, as the `tizen` component).
    pub(crate) fn tizen(
        &self,
        prebuilt: &Path,
        dev: bool,
        archs: &[crate::tizen::Arch],
    ) -> anyhow::Result<PathBuf> {
        if self.nsh == Nsh::Registry {
            bail!(
                "an app's Rust crates build for --target tizen against a checkout of nsh: nsh-platform-tizen is not \
                 on crates.io (it ships built, as the tizen component). Have the app's crates take nsh's crates from \
                 a checkout by path (`nsh init --template rust --nsh-source <dir>`)"
            );
        }
        let ws = self.tizen_workspace()?;
        let targets = crate::runtime::tizen_targets()?;
        let out = self
            .workspace
            .join(if dev { "tizen-dev" } else { "tizen-release" });
        fs::create_dir_all(&out)?;
        for file in [crate::tizen::HOST, crate::tizen::HOST_DEPS] {
            if prebuilt.join(file).exists() {
                install(&prebuilt.join(file), &out.join(file))?;
            }
        }
        let package = self.bin("tizen-lib");
        let artifact = format!("lib{}.so", self.tizen_lib());
        let features: &[&str] = if dev { &["--features", "dev"] } else { &[] };
        for &arch in archs {
            let (cmd, spec, rustlib_bin) = crate::tizen::cross_command(arch, &targets)?;
            let build = Build {
                workspace: &ws,
                package: &package,
                triple: None,
                release: true,
                profile: None,
                extra: features,
                artifact: &artifact,
                what: &format!("libnsh.so of {} for {}", self.packages(), arch.name()),
            };
            let lib = self.build_tizen(cmd, &spec, &build)?;
            let step = ui::Step::start(format!("checking the symbols of {}", build.what));
            crate::tizen::symbols::check_library(
                &rustlib_bin,
                &lib,
                &targets.join(crate::tizen::ALLOWLIST),
                crate::tizen::ENTRY,
            )?;
            step.done(format!("checked the symbols of {}", build.what));
            let dir = out.join(arch.name());
            fs::create_dir_all(&dir)?;
            // The symbols stay in the target directory's copy.
            run_checked(
                crate::tizen::strip_command(&rustlib_bin, &lib, &dir.join("libnsh.so")),
                &format!("stripping {}", build.what),
            )?;
        }
        Ok(out)
    }

    /// [`Self::build_with`] for a Tizen target spec (`spec`, a JSON file):
    /// the artifact is in the target directory under the spec's name.
    fn build_tizen(
        &self,
        mut cmd: Command,
        spec: &Path,
        build: &Build<'_>,
    ) -> anyhow::Result<PathBuf> {
        cmd.arg("build")
            .arg("--manifest-path")
            .arg(build.workspace.join("Cargo.toml"))
            .args(["-p", build.package])
            .arg("--target")
            .arg(spec)
            .arg("--release")
            .args(build.extra)
            .env("CARGO_TARGET_DIR", self.target_dir()?);
        if let Err(error) = run_workspace_cargo(build.workspace, &mut cmd, build.what) {
            if RESTARTED.load(std::sync::atomic::Ordering::Relaxed) {
                self.wait_after(&error)?;
                return Err(Restart.into());
            }
            return Err(error);
        }
        let name = spec.file_stem().context("a target spec without a name")?;
        Ok(self
            .target_dir()?
            .join(name)
            .join("release")
            .join(build.artifact))
    }

    /// [`Self::android`]; `rust`: a Rust app's runner library, with no
    /// development support.
    fn android_runtime(
        &self,
        prebuilt: &Path,
        dev: bool,
        development: bool,
        rust: bool,
        abis: &[String],
    ) -> anyhow::Result<PathBuf> {
        let sdk = crate::android::Sdk::find()?;
        if !rust {
            self.write_android(&self.workspace, !dev)?;
        }
        let out = self
            .workspace
            .join(android_runtime_dir(rust, dev, development));
        fs::create_dir_all(&out)?;
        install(&prebuilt.join("classes.dex"), &out.join("classes.dex"))?;
        for entry in fs::read_dir(prebuilt.join("lib"))? {
            let abi = entry?.file_name().to_string_lossy().into_owned();
            // Only what the APK takes: each ABI is a build of its own.
            if !abis.is_empty() && !abis.contains(&abi) {
                continue;
            }
            let triple = match abi.as_str() {
                "arm64-v8a" => "aarch64-linux-android",
                "armeabi-v7a" => "armv7-linux-androideabi",
                "x86_64" => "x86_64-linux-android",
                "x86" => "i686-linux-android",
                other => bail!("unknown Android ABI {other}"),
            };
            // A Rust app's library has no development support (it has no
            // JS to reload): `nsh run` builds it in debug.
            // A TSX app's release library has only the features `nsh package`
            // chose ([`set_runner_features`]).
            let trimmed = if !dev && !rust {
                runner_feature_args("nsh-platform-android")
            } else {
                Vec::new()
            };
            let trimmed: Vec<&str> = trimmed.iter().map(String::as_str).collect();
            let features: &[&str] = if dev && !rust {
                &["--features", "dev"]
            } else {
                &trimmed
            };
            let package = self.bin(if rust { "rust-android" } else { "android" });
            let artifact = format!("lib{}.so", self.android_lib(rust));
            let build = Build {
                workspace: &self.workspace,
                package: &package,
                triple: Some(triple),
                release: !dev,
                // A release library is a runner like the desktop ones: fat
                // LTO over one codegen unit. `release` alone has neither, and
                // made an app's library far larger than its desktop runner.
                // A development session (`nsh run --target android`, which
                // rebuilds this library on every change) links `release`
                // alone: minutes of LTO per edit is not worth the size there.
                profile: android_lib_profile(dev, development),
                extra: features,
                artifact: &artifact,
                what: &match self.packages() {
                    // A TSX app's own library (`runner_only`) has no crates.
                    p if p.is_empty() => format!("libnsh.so for {abi}"),
                    p => format!("libnsh.so of {p} for {abi}"),
                },
            };
            let mut cargo = sdk.ndk_cargo(triple)?;
            // The runner profile strips, but `symbols/<abi>` below keeps the
            // symbol table for crash reports: the APK's copy is stripped here.
            cargo.env("CARGO_PROFILE_RUNNER_STRIP", "false");
            let lib = self.build_with(cargo, &build)?;
            let dir = out.join("lib").join(&abi);
            fs::create_dir_all(&dir)?;
            let dest = dir.join("libnsh.so");
            // `symbols/<abi>` keeps the library whole, for `ndk-stack`,
            // debuggers and Play Console.
            let symbols = out.join("symbols").join(&abi).join("libnsh.so");
            if dev {
                // Without its debug info: most of a debug build, it made an
                // app's development APK too large to update on an emulator.
                // The symbol table stays, for the names in crash reports.
                install_stripped(&lib, &dest, &symbols, |from, to| sdk.strip_debug(from, to))?;
            } else {
                // Without its symbol tables and debug info, which APKs
                // store uncompressed.
                install_stripped(&lib, &dest, &symbols, |from, to| sdk.strip(from, to))?;
            }
        }
        Ok(out)
    }
}

/// A `cargo build` of a package of the workspace ([`RustApp::build_with`]).
#[derive(Clone, Copy)]
struct Build<'a> {
    /// The workspace it is a package of.
    workspace: &'a Path,
    package: &'a str,
    /// The target (`None`: the host).
    triple: Option<&'a str>,
    release: bool,
    /// A profile of its own (`web`), instead of `release`'s.
    profile: Option<&'a str>,
    /// More arguments (features).
    extra: &'a [&'a str],
    /// The file it makes, in the target directory.
    artifact: &'a str,
    /// What the step says it builds.
    what: &'a str,
}

/// Link arguments belong to the final cdylib, so apps' Android runtimes
/// need the same ones as `nsh-platform-android`'s `build.rs`: 16 KB
/// alignment and packed relocations.
const ANDROID_BUILD_RS: &str = r#"//! Android's shared runtime supports both 4 KB and 16 KB page sizes, and
//! packs its dynamic relocations.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,common-page-size=16384");
        println!("cargo:rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs=android");
    }
}
"#;

/// The `build.rs` of the web runtimes: the 8 MiB stack nsh's own has.
const WEB_BUILD_RS: &str = "//! The web runtime's stack: 8 MiB, as nsh's own (`.cargo/config.toml`).\n\n\
    fn main() {\n    if std::env::var(\"CARGO_CFG_TARGET_ARCH\").as_deref() == Ok(\"wasm32\") {\n        \
    println!(\"cargo:rustc-link-arg=-zstack-size=8388608\");\n    }\n}\n";

impl RustApp {
    /// The `[dependencies]` lines of its crates, for a generated crate.
    fn dependencies(&self) -> String {
        let lines: Vec<String> = self
            .crates
            .iter()
            .map(|c| {
                if self.retargeted {
                    c.dependency_at(&self.workspace.join("app-crates").join(&c.package))
                } else {
                    c.dependency()
                }
            })
            .collect();
        lines.join("\n")
    }

    /// Where the workspace patches the nshm `package` installed in `dir`
    /// to: its retargeted manifest in `app-crates/` when the app's crates
    /// are retargeted and it is one of them written there
    /// ([`write_retargeted`]), as [`Self::dependencies`] links it; else
    /// `dir`.
    fn module_dir(&self, package: &str, dir: &Path) -> PathBuf {
        let written = self.retargeted
            && self
                .crates
                .iter()
                .any(|c| c.package == package && !c.is_fetched());
        if written {
            self.workspace.join("app-crates").join(package)
        } else {
            dir.to_path_buf()
        }
    }

    /// The UI sets of the generated code: `nsh/base`, then the app's, one per
    /// crate ([`Self::app_sets`]).
    fn sets(&self) -> String {
        let mut sets = vec!["nsh_base::registry()".to_owned()];
        sets.extend(self.crates.iter().map(|c| format!("{}()", set_fn(c))));
        format!("vec![{}]", sets.join(", "))
    }

    /// Resolves Cargo dependency lines (`split_<pkg> = { ... }`) for any
    /// split-capable served UI sets (`Registry::split_parts`) in `described`.
    fn resolve_split_deps(
        &self,
        described: &[crate::web::AppSet],
    ) -> std::collections::BTreeMap<String, String> {
        let mut wanted: Vec<&str> = described
            .iter()
            .filter_map(|s| s.split_package.as_deref())
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        if wanted.is_empty() {
            return std::collections::BTreeMap::new();
        }
        let manifest = self.workspace.join("Cargo.toml");
        if !manifest.is_file() {
            return std::collections::BTreeMap::new();
        }
        let mut cmd = Command::new(cargo());
        cmd.current_dir(&self.workspace)
            .args(["metadata", "--format-version", "1", "--offline"]);
        if self.workspace.join("Cargo.lock").is_file() {
            cmd.arg("--locked");
        }
        let Ok(output) = cmd
            .arg("--manifest-path")
            .arg(&manifest)
            .stderr(std::process::Stdio::null())
            .output()
        else {
            return std::collections::BTreeMap::new();
        };
        if !output.status.success() {
            return std::collections::BTreeMap::new();
        }
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            return std::collections::BTreeMap::new();
        };
        let Some(packages) = metadata["packages"].as_array() else {
            return std::collections::BTreeMap::new();
        };
        let mut resolved = std::collections::BTreeMap::new();
        for pkg_name in wanted {
            let Some(p) = packages
                .iter()
                .find(|p| p["name"].as_str() == Some(pkg_name))
            else {
                continue;
            };
            let alias = split_dep_ident(pkg_name);
            let line = match cargo_source(p) {
                Ok(Some(keys)) => format!(
                    "{alias} = {{ package = {pkg_name:?}, {keys}, default-features = false }}"
                ),
                Ok(None) => {
                    let Some(dir) = p["manifest_path"]
                        .as_str()
                        .and_then(|m| Path::new(m).parent())
                    else {
                        continue;
                    };
                    let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
                    format!(
                        "{alias} = {{ package = {pkg_name:?}, path = {:?}, default-features = false }}",
                        dir.to_string_lossy()
                    )
                }
                Err(_) => continue,
            };
            resolved.insert(pkg_name.to_owned(), line);
        }
        resolved
    }

    /// The UI sets of a release runner for `gates` and `described`: narrows
    /// `nsh/base` via `nsh_base::registry_of`, each split `#[native_module]`
    /// crate via its `__nsh_native_part_*` functions, and each split-capable
    /// served UI set (`Registry::split_parts`) via `set_of([parts::*])`.
    fn runner_sets_with<'a>(
        &'a self,
        gates: &[String],
        described: &[crate::web::AppSet],
        resolved_split: &std::collections::BTreeMap<String, String>,
    ) -> RunnerSets<'a> {
        let base_parts: Vec<String> = gates
            .iter()
            .filter_map(|gate| gate.strip_prefix("nsh_part_"))
            .map(str::to_owned)
            .collect();
        let mut sets = vec![base_set_of(&base_parts)];
        let mut whole_crates = Vec::new();
        let mut split_deps = Vec::new();
        let has_gate = |g: &str| gates.iter().any(|x| x == g);

        for krate in &self.crates {
            let specifier = specifier_of(&krate.dir).unwrap_or_else(|| krate.name());
            let Some(app_set) = described.iter().find(|s| s.specifier == specifier) else {
                sets.push(format!("{}()", set_fn(krate)));
                whole_crates.push(krate);
                continue;
            };
            if app_set.parts.is_empty() && app_set.split_served_parts.is_empty() {
                if has_gate(&crate::web::ui_set_gate(&app_set.specifier)) {
                    sets.push(format!("{}()", set_fn(krate)));
                    whole_crates.push(krate);
                }
                continue;
            }
            let mut kept_parts: Vec<&str> = app_set
                .parts
                .iter()
                .filter(|p| has_gate(&crate::web::ui_set_part_gate(&app_set.specifier, &p.name)))
                .map(|p| p.name.as_str())
                .collect();
            // Fallback: if a promoted split-capable served set could not be
            // resolved into `Cargo.toml`, keep its parent's `__serve_*` part
            // whenever any gate of that served set is active.
            for (served_spec, parent_part) in &app_set.split_served_parts {
                let Some(served_set) = described.iter().find(|s| s.specifier == *served_spec)
                else {
                    continue;
                };
                let resolved = served_set
                    .split_package
                    .as_deref()
                    .is_some_and(|pkg| resolved_split.contains_key(pkg));
                if resolved {
                    continue;
                }
                let needed = has_gate(&crate::web::ui_set_gate(served_spec))
                    || served_set
                        .parts
                        .iter()
                        .any(|p| has_gate(&crate::web::ui_set_part_gate(served_spec, &p.name)));
                if needed && !kept_parts.contains(&parent_part.as_str()) {
                    kept_parts.push(parent_part.as_str());
                }
            }
            if kept_parts.is_empty() {
                continue;
            }
            if app_set.split_served_parts.is_empty() && kept_parts.len() == app_set.parts.len() {
                sets.push(format!("{}()", set_fn(krate)));
                whole_crates.push(krate);
                continue;
            }
            let mut block = format!(
                "{{ let mut set = nsh_core::element::Registry::ui_set({:?}); ",
                app_set.specifier
            );
            for part_name in kept_parts {
                block.push_str(&format!("{}::{PART}{part_name}(&mut set); ", krate.name()));
            }
            block.push_str("set }");
            sets.push(block);
        }

        // Split-capable served UI sets (`Registry::split_parts`).
        for set in described {
            let Some(pkg) = set.split_package.as_deref() else {
                continue;
            };
            let Some(dep_line) = resolved_split.get(pkg) else {
                continue;
            };
            let kept_parts: Vec<&str> = set
                .parts
                .iter()
                .filter(|p| has_gate(&crate::web::ui_set_part_gate(&set.specifier, &p.name)))
                .map(|p| p.name.as_str())
                .collect();
            let has_base = has_gate(&crate::web::ui_set_gate(&set.specifier));
            if kept_parts.is_empty() && !has_base {
                continue;
            }
            if !split_deps.contains(dep_line) {
                split_deps.push(dep_line.clone());
            }
            let ident = split_dep_ident(pkg);
            if !set.parts.is_empty() && kept_parts.len() == set.parts.len() {
                sets.push(format!("{ident}::set()"));
            } else if kept_parts.is_empty() {
                sets.push(format!(
                    "{ident}::set_of(::core::iter::empty::<{ident}::parts::Part>())"
                ));
            } else {
                let items: Vec<String> = kept_parts
                    .iter()
                    .map(|p| format!("{ident}::parts::{p} as {ident}::parts::Part"))
                    .collect();
                sets.push(format!("{ident}::set_of([{}])", items.join(", ")));
            }
        }

        RunnerSets {
            expr: format!("vec![{}]", sets.join(", ")),
            whole_crates,
            split_deps,
        }
    }

    /// The UI sets of a Rust app's runners and web runtime: `nsh/base`'s core part
    /// only, then the app's ([`Self::sets`]). A Rust app runs no JS: its
    /// code makes each of `nsh/base`'s components by type
    /// (`nsh_base::button()`), which links that component's code where it
    /// is used. On the web, what it makes by name
    /// (`ComponentElement::by_name`) registers when the page runs the
    /// part's gate (`nsh_part_*`, the runtime's feature `rust-parts`),
    /// from a side module that `nsh package` splits off. What the app
    /// needs of the set itself is the theme's tokens, which every set of
    /// `nsh/base` has, and the built-in scroll bars, the core part's.
    /// Registering every part would link every component into the module,
    /// the ones the app never makes included (`nsh_base::registry_of`).
    fn rust_sets(&self) -> String {
        let mut sets = vec![
            "nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part])".to_owned(),
        ];
        sets.extend(self.crates.iter().map(|c| format!("{}()", set_fn(c))));
        format!("vec![{}]", sets.join(", "))
    }

    /// The app's own UI sets for the generated code, without `nsh/base`'s
    /// ([`Self::sets`]).
    fn app_only_sets(&self) -> String {
        let sets: Vec<String> = self
            .crates
            .iter()
            .map(|c| format!("{}()", set_fn(c)))
            .collect();
        format!("vec![{}]", sets.join(", "))
    }

    /// The web runtime's gates of the app's sets: one
    /// `nsh_platform_web::ui_set!` per crate, exporting
    /// [`crate::web::ui_set_gate`] of its specifier, which registers the
    /// crate's set ([`Self::app_sets`]) with its submodules and the sets it
    /// serves (an import of one of those keeps this gate:
    /// `web::described_app_sets`). `nsh/base` is the runtime's own (its parts'
    /// `nsh_part_*`).
    ///
    /// A set made of parts (`#[native_module]`, as `described`
    /// says) has a gate per part instead, [`crate::web::ui_set_part_gate`],
    /// which names only its part's function (`app::__nsh_native_part_maps`),
    /// so the runtime keeps and splits off each part's code on its own.
    fn set_gates(
        &self,
        cfg: &str,
        described: &[crate::web::AppSet],
        resolved_split: &std::collections::BTreeMap<String, String>,
    ) -> String {
        let mut out: String = self
            .crates
            .iter()
            .map(|krate| {
                let specifier = specifier_of(&krate.dir).unwrap_or_else(|| krate.name());
                let app_set = described.iter().find(|s| s.specifier == specifier);
                let parts = app_set.map(|s| s.parts.as_slice()).unwrap_or_default();
                let unresolved_served: Vec<&str> = app_set
                    .map(|s| {
                        s.split_served_parts
                            .iter()
                            .filter(|(served_spec, _)| {
                                !described.iter().any(|ds| {
                                    ds.specifier == *served_spec
                                        && ds
                                            .split_package
                                            .as_deref()
                                            .is_some_and(|pkg| resolved_split.contains_key(pkg))
                                })
                            })
                            .map(|(_, parent_part)| parent_part.as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                if parts.is_empty() && unresolved_served.is_empty() {
                    return format!(
                        "{cfg}nsh_platform_web::ui_set!({}, {}());\n",
                        crate::web::ui_set_gate(&specifier),
                        set_fn(krate)
                    );
                }
                let mut block = self.part_gates(cfg, krate, &specifier, parts);
                for (offset, part_name) in unresolved_served.iter().enumerate() {
                    let index = parts.len() + offset;
                    block.push_str(&format!(
                        "{cfg}nsh_platform_web::ui_set_part!({}, {specifier:?}, {part_name:?}, {index}, {}::{PART}{part_name});\n",
                        crate::web::ui_set_part_gate(&specifier, part_name),
                        krate.name(),
                    ));
                }
                block
            })
            .collect();
        for set in described {
            let Some(pkg) = set.split_package.as_deref() else {
                continue;
            };
            if !resolved_split.contains_key(pkg) {
                continue;
            }
            let ident = split_dep_ident(pkg);
            for (index, part) in set.parts.iter().enumerate() {
                out.push_str(&format!(
                    "{cfg}nsh_platform_web::ui_set_part!({}, {:?}, {:?}, {index}, {ident}::parts::{});\n",
                    crate::web::ui_set_part_gate(&set.specifier, &part.name),
                    set.specifier,
                    part.name,
                    part.name,
                ));
            }
        }
        out
    }

    /// The gates of `parts`, the parts of `krate`'s set imported as
    /// `specifier`: one `nsh_platform_web::ui_set_part!` each, exporting
    /// [`crate::web::ui_set_part_gate`], which names only its part's function.
    fn part_gates(
        &self,
        cfg: &str,
        krate: &AppCrate,
        specifier: &str,
        parts: &[PartDescription],
    ) -> String {
        parts
            .iter()
            .enumerate()
            .map(|(index, part)| {
                format!(
                    "{cfg}nsh_platform_web::ui_set_part!({}, {specifier:?}, {:?}, {index}, {}::{PART}{});\n",
                    crate::web::ui_set_part_gate(specifier, &part.name),
                    part.name,
                    krate.name(),
                    part.name,
                )
            })
            .collect()
    }

    /// A function per crate (`set_app_charts()`), for the generated code
    /// (each item under `cfg`): the crate's UI set, the [`ENTRY`]
    /// `#[native_module]` makes in it. Each glob-imports its crate in a
    /// block, which shadows the module's import of nsh's stand-in, so a
    /// crate without the entry fails to build with a message saying what to
    /// add rather than "cannot find function", on the line of that crate.
    fn app_sets(&self, cfg: &str) -> String {
        set_fns(cfg, &self.crates.iter().collect::<Vec<_>>())
    }

    /// `app_components()`, for the generated code of the platform `key`
    /// (`windows`; its crate `platform`, `nsh_platform_windows`), under
    /// `cfg`: the native components each crate registers there, with the
    /// entry `#[native_components(<key>)]` makes in it ([`COMPONENTS_ENTRY`]).
    /// Each crate's call glob-imports it in a block, as [`Self::app_sets`]
    /// does, over nsh's stand-in, which registers nothing: most crates have
    /// no native components. The parameter's name is nsh's (`__nsh_`), as
    /// the entry's: the glob would shadow it with any value of the same name
    /// the crate exports (`pub fn components`).
    fn app_components(&self, cfg: &str, platform: &str, key: &str) -> String {
        let entry = format!("{COMPONENTS_ENTRY}{key}");
        let mut calls = String::new();
        for krate in &self.crates {
            calls.push_str(&format!(
                "    {{\n        #[allow(unused_imports)]\n        use {}::*;\n        \
                 {entry}(__nsh_components); // the crate {} ({})\n    }}\n",
                krate.name(),
                krate.package,
                krate.origin(),
            ));
        }
        format!(
            "\n/// The app's native components on this platform: what `#[native_components({key})]` registers in its crates.\n\
             {cfg}fn app_components(__nsh_components: &{platform}::Components) {{\n{calls}}}\n\
             \n// Without the entry: nsh's stand-in, which registers nothing.\n\
             {cfg}#[allow(unused_imports)]\nuse nsh_core::element::__private::no_native_components as {entry};\n"
        )
    }

    /// `app_root()`, a Rust app's root (`nsh.json` `"root"`, `"theme"`, `"themeOverrides"`,
    /// `"appearance"`, `"statusBar"`: a component of the first crate `"rust"` lists), for
    /// the generated code, under `cfg`.
    fn root_fn(&self, cfg: &str, root: &RootConfig) -> String {
        let krate = self.crates.first().map(AppCrate::name).unwrap_or_default();
        root_fn(cfg, &krate, root)
    }
}

/// Generated UI set expression, remaining whole-set crates, and extra
/// split-served Cargo dependency lines for a release runner.
struct RunnerSets<'a> {
    expr: String,
    whole_crates: Vec<&'a AppCrate>,
    split_deps: Vec<String>,
}

/// The platform (`#[native_components(<platform>)]`) whose native
/// components the generated crate `dir` registers: the desktops' standalone
/// backends and iOS (`windows-host`, `windows-app`, `rust-windows`,
/// `ios-host`, ...).
fn components_platform(dir: &str) -> Option<&'static str> {
    let platform = dir.strip_prefix("rust-").unwrap_or(dir);
    ["windows", "macos", "linux", "ios"]
        .into_iter()
        .find(|key| {
            platform
                .strip_prefix(key)
                .is_some_and(|rest| rest.is_empty() || rest == "-host" || rest == "-app")
        })
}

/// [`RustApp::app_sets`] for `crates`: a function per crate, and nsh's
/// stand-in, or nothing for no crate.
fn set_fns(cfg: &str, crates: &[&AppCrate]) -> String {
    if crates.is_empty() {
        return String::new();
    }
    let mut code = String::new();
    for krate in crates {
        code.push_str(&format!(
            "\n/// The UI set of the crate {}: the entry `#[native_module(\"…\")]` makes in it.\n\
             {cfg}fn {}() -> nsh_core::element::Registry {{\n    \
             #[allow(unused_imports)]\n    use {}::*;\n    \
             {ENTRY}() // the crate {} ({})\n}}\n",
            krate.package,
            set_fn(krate),
            krate.name(),
            krate.package,
            krate.origin(),
        ));
    }
    code.push_str(&format!(
        "\n// Without the entry: nsh's stand-in, which fails the build saying what to add.\n\
         {cfg}#[allow(unused_imports)]\nuse nsh_core::element::__private::no_native_module as {ENTRY};\n"
    ));
    code
}

/// The parts of `krate`'s UI set, as `described` (the app's sets) has
/// them: none for a set of one function, or one not described.
fn parts_of<'a>(krate: &AppCrate, described: &'a [crate::web::AppSet]) -> &'a [PartDescription] {
    let specifier = specifier_of(&krate.dir).unwrap_or_else(|| krate.name());
    described
        .iter()
        .find(|s| s.specifier == specifier)
        .map(|s| s.parts.as_slice())
        .unwrap_or_default()
}

/// The function of the generated code that makes the UI set of `krate`
/// ([`RustApp::app_sets`]).
fn set_fn(krate: &AppCrate) -> String {
    format!("set_{}", krate.name())
}

/// The function of the describe program that makes the UI set of `krate`
/// from its parts ([`SPLIT`]).
fn split_fn(krate: &AppCrate) -> String {
    format!("split_{}", krate.name())
}

/// `app_root()`, a Rust app's root (`nsh.json` `"root"`, `"theme"`,
/// `"themeOverrides"`, `"appearance"`, `"statusBar"`, `"id"`, `"schemes"`, `"window"`,
/// `"capabilities"`) in the crate the generated code links as `krate`, under
/// `cfg`.
pub(crate) fn root_fn(cfg: &str, krate: &str, root: &RootConfig) -> String {
    let mut make = format!(
        "nsh_core::element::Root::of::<{krate}::{}>()",
        root.component
    );
    if let Some(id) = &root.app_id {
        make.push_str(&format!("\n        .app_id({id:?})"));
    }
    make.push_str(&format!("\n        .app_info_json({:?})", root.app_info));
    if let Some(translations) = &root.translations {
        make.push_str(&format!(
            "\n        .translations_json(include_str!({:?}))",
            translations.to_string_lossy()
        ));
    }
    // The web links first: `links_json` sets the app's links whole, and
    // `url_schemes` then its schemes (with the core's own `file:`).
    if let Some(links) = &root.links {
        make.push_str(&format!("\n        .links_json({links:?})"));
    }
    if !root.url_schemes.is_empty() {
        make.push_str(&format!("\n        .url_schemes({:?})", root.url_schemes));
    }
    if let Some(capabilities) = &root.capabilities {
        make.push_str(&format!("\n        .capabilities_json({capabilities:?})"));
    }
    if let Some(appearance) = &root.appearance {
        let variant = if appearance == "dark" {
            "Dark"
        } else {
            "Light"
        };
        make.push_str(&format!(
            "\n        .appearance(nsh_core::element::Appearance::{variant})"
        ));
    }
    if let Some(setting) = root
        .status_bar
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
        .map(|v| nsh_core::StatusBarSetting::from_json(&v))
    {
        let mut make_setting = "nsh_core::StatusBarSetting::default()".to_owned();
        if let Some(style) = setting.style {
            let variant = match style {
                nsh_core::StatusBarStyle::Default => "Default",
                nsh_core::StatusBarStyle::Light => "Light",
                nsh_core::StatusBarStyle::Dark => "Dark",
            };
            make_setting.push_str(&format!(".foreground(nsh_core::StatusBarStyle::{variant})"));
        }
        if let Some(hidden) = setting.hidden {
            make_setting.push_str(&format!(".hidden({hidden})"));
        }
        make.push_str(&format!("\n        .status_bar({make_setting})"));
    }
    if let Some(window) = &root.window {
        make.push_str(&format!("\n        .main_window_json({window:?})"));
    }
    if let Some(application) = &root.application {
        make.push_str(&format!("\n        .application_json({application:?})"));
    }
    format!(
        "\n/// The app's root (`nsh.json` `\"root\"`), with its theme, appearance and\n\
         /// status bar.\n\
         {cfg}fn app_root() -> nsh_core::element::Root {{\n    {make}\n}}\n"
    )
}

/// Runs `command`, a step `doing` something, failing with its output when
/// it fails.
fn run_checked(mut command: Command, doing: &str) -> anyhow::Result<()> {
    let step = ui::Step::start(doing.to_owned());
    let output = command
        .output()
        .with_context(|| format!("run {:?}", command.get_program()))?;
    if !output.status.success() {
        return Err(ui::failure(
            format!("{doing} failed"),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    step.done(doing.to_owned());
    Ok(())
}

/// What tells one build of `program` from another: its size and time.
fn stamp(program: &Path) -> anyhow::Result<String> {
    let metadata = fs::metadata(program).with_context(|| format!("no {}", program.display()))?;
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    Ok(format!("{}:{}", metadata.len(), modified.as_nanos()))
}

/// The sets of `crates` (`what` the steps call them) in `text`, the output
/// of their describe program: a description of this nsh's format and
/// version. Each set is of the crate whose entry serves it
/// (`SetDescription::entry`): the crate's own set first, imported by the
/// crate's specifier, then its submodules and the sets it serves
/// (`Registry::serve`), each by a specifier of its own
/// ([`check_specifiers`]), and how each is split ([`SetSplit`], of the
/// crates' own sets). No two sets, nsh's included, may register one
/// component ([`nsh_core::element::description::component_clash`]).
fn read_description(
    text: &str,
    crates: &[AppCrate],
    what: &str,
) -> anyhow::Result<(Vec<SetDescription>, Vec<SetSplit>)> {
    let description = Description::from_json(text)
        .map_err(|e| anyhow::anyhow!("the description of {what}: {e}"))?;
    if description.nsh != VERSION {
        bail!(
            "{what} were described by nsh {} and this nsh is {VERSION}",
            description.nsh
        );
    }
    if let Some(set) = description.sets.iter().find(|s| s.entry >= crates.len()) {
        bail!(
            "the description of {what} has a UI set ({:?}) of crate {} for {} crates",
            set.specifier,
            set.entry + 1,
            crates.len()
        );
    }
    let parts = nsh_core::element::description::parts_from_json(text)
        .map_err(|e| anyhow::anyhow!("the description of {what}: {e}"))?;
    let splits: Vec<SetSplit> = description
        .sets
        .iter()
        .map(|set| {
            let parts = parts.iter().find(|p| p.specifier == set.specifier);
            SetSplit {
                specifier: set.specifier.clone(),
                parts: parts.map(|p| p.parts.clone()).unwrap_or_default(),
                split_changes: parts.is_some_and(|p| p.split_changes),
                foreign: false,
                split_package: parts.and_then(|p| p.split_package.clone()),
                served_by: parts.and_then(|p| p.served_by.clone()),
            }
        })
        .collect();
    check_specifiers(crates, &description.sets, &splits)?;
    let all: Vec<SetDescription> = crate::own_set_descriptions()
        .iter()
        .chain(&description.sets)
        .cloned()
        .collect();
    if let Some(clash) = nsh_core::element::description::component_clash(&all) {
        bail!("{clash}");
    }
    Ok((description.sets, splits))
}

/// Checks the specifiers of `sets`, each of the crate of `crates` whose
/// entry serves it (`SetDescription::entry`): each crate has its own set,
/// the first of its sets, and every set is imported by its specifier, so
/// none may be one of nsh's modules or another set's.
fn check_specifiers(
    crates: &[AppCrate],
    sets: &[SetDescription],
    splits: &[SetSplit],
) -> anyhow::Result<()> {
    let nsh: Vec<&str> = nsh_core::js::NATIVE_MODULES
        .iter()
        .copied()
        .chain(
            nsh_core::runtime::registries()
                .iter()
                .filter_map(|r| r.specifier()),
        )
        .chain(
            crate::own_set_descriptions()
                .iter()
                .map(|s| s.specifier.as_str()),
        )
        .collect();
    // Each crate's own set: the first its entry lists.
    let own = |entry: usize| sets.iter().position(|s| s.entry == entry);
    for (i, krate) in crates.iter().enumerate() {
        if own(i).is_none() {
            bail!(
                "the crate {} has no UI set of its own: another crate of the app has the same set, as its own or one it serves (`Registry::serve`); list the crate in nsh.json \"rust\" or serve its set, not both",
                krate.package
            );
        }
    }
    for (k, set) in sets.iter().enumerate() {
        let specifier = set.specifier.as_str();
        let krate = &crates[set.entry].package;
        let is_own = own(set.entry) == Some(k);
        if nsh.contains(&specifier) {
            if is_own {
                bail!(
                    "the crate {krate} is imported as {specifier:?}, one of nsh's own modules: give its `#[native_module(\"…\")]` a specifier of its own"
                );
            }
            bail!(
                "the crate {krate} serves {specifier:?}, one of nsh's own modules: nsh serves it already"
            );
        }
        if let Some(j) = sets[..k].iter().position(|s| s.specifier == specifier) {
            let other_crate = &crates[sets[j].entry].package;
            if is_own && own(sets[j].entry) == Some(j) {
                bail!(
                    "the crates {other_crate} and {krate} are both imported as {specifier:?}: give each crate of the app a `#[native_module(\"…\")]` specifier of its own"
                );
            }
            bail!(
                "the crates {other_crate} and {krate} both have a UI set imported as {specifier:?}: a specifier is one module"
            );
        }
    }
    // The web runtime exports a gate per set, or per part of a set
    // registered in parts, named after its specifier and the part's name
    // (`crate::web::ui_set_gate`), which writes some characters alike: two
    // of them must still differ.
    let mut gates: Vec<(String, String)> = Vec::new();
    for (k, (set, split)) in sets.iter().zip(splits).enumerate() {
        if own(set.entry) != Some(k) && split.split_package.is_none() {
            continue;
        }
        let krate = &crates[set.entry];
        let specifier = &set.specifier;
        let named: Vec<(String, String)> = if split.parts.is_empty() {
            vec![(
                crate::web::ui_set_gate(specifier),
                format!("the UI set {specifier:?} of the crate {}", krate.package),
            )]
        } else {
            split
                .parts
                .iter()
                .map(|part| {
                    (
                        crate::web::ui_set_part_gate(specifier, &part.name),
                        format!(
                            "the part {:?} of the UI set {specifier:?} of the crate {}",
                            part.name, krate.package
                        ),
                    )
                })
                .collect()
        };
        for (gate, what) in named {
            if let Some((_, other)) = gates.iter().find(|(g, _)| *g == gate) {
                bail!(
                    "{other} and {what} have the same name in the web runtime, `{gate}`: give the set another specifier, or register the component by another name (a part is named after the type as its `register` call writes it, so a `use … as` alias renames it)"
                );
            }
            gates.push((gate, what));
        }
    }
    Ok(())
}

/// Copies `from` to `to` unless `to` already holds the same bytes. File
/// times cannot tell: an installed runtime component keeps its archive's
/// times (the release build's), older than a copy taken from another
/// runtime (#5333).
fn install(from: &Path, to: &Path) -> anyhow::Result<()> {
    let len = |p: &Path| fs::metadata(p).map(|m| m.len()).ok();
    if len(to).is_some() && len(to) == len(from) && fs::read(to).ok() == fs::read(from).ok() {
        return Ok(());
    }
    fs::copy(from, to).with_context(|| format!("copy {} to {}", from.display(), to.display()))?;
    Ok(())
}

/// Whether `file` exists and is no older than `source`.
fn up_to_date(file: &Path, source: &Path) -> bool {
    let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    modified(file).is_some() && modified(file) >= modified(source)
}

/// Installs both release artifacts. Older CLIs copied an unstripped library
/// to `to`; its timestamp alone cannot establish that stripping has run.
fn install_stripped(
    from: &Path,
    to: &Path,
    symbols: &Path,
    strip: impl FnOnce(&Path, &Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if up_to_date(to, from) && up_to_date(symbols, from) {
        return Ok(());
    }
    fs::create_dir_all(symbols.parent().context("symbols directory")?)?;
    strip(from, to)?;
    fs::copy(from, symbols)?;
    Ok(())
}

/// Moves the executable at `exe` aside, so Cargo can write a new one in its
/// place, and returns where it went (`None`: there was none, or it could not
/// be moved, and Cargo reports why it cannot replace it). Windows does not let
/// a running executable be replaced or deleted (Cargo's "failed to remove
/// file … (os error 5)" while `nsh run` builds anew the development host it
/// runs), but lets it be renamed: it goes to `<name>.old<n>.exe` beside it
/// and runs on from there. Earlier copies are deleted first; those still
/// running stay, and are deleted by a later build.
fn move_aside(exe: &Path) -> Option<PathBuf> {
    if !exe.is_file() {
        return None;
    }
    let dir = exe.parent()?;
    let stem = exe.file_stem()?.to_str()?;
    let ext = exe
        .extension()
        .and_then(|e| e.to_str())
        .map_or(String::new(), |e| format!(".{e}"));
    let prefix = format!("{stem}.old");
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(n) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(&ext))
            && n.parse::<u32>().is_ok()
        {
            // Fails while that copy still runs: it is kept until it ends.
            let _ = fs::remove_file(entry.path());
        }
    }
    let old = (0u32..)
        .map(|n| dir.join(format!("{prefix}{n}{ext}")))
        .find(|old| !old.exists())?;
    match fs::rename(exe, &old) {
        Ok(()) => {
            ui::debug(format!(
                "moved {} aside to {}",
                ui::path(exe),
                ui::path(&old)
            ));
            Some(old)
        }
        Err(error) => {
            ui::debug(format!("could not move {} aside: {error}", ui::path(exe)));
            None
        }
    }
}

/// After a failed build, puts back the executables [`move_aside`] moved
/// where Cargo wrote none, so the last good one stays where it was.
fn put_back(aside: &[(PathBuf, PathBuf)]) {
    for (exe, old) in aside {
        if !exe.exists()
            && let Err(error) = fs::rename(old, exe)
        {
            ui::debug(format!("could not put {} back: {error}", ui::path(exe)));
        }
    }
}

/// The target directory Cargo reports for the workspace at `workspace`.
pub(crate) fn cargo_target_directory(workspace: &Path) -> Option<PathBuf> {
    let out = Command::new(cargo())
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(workspace.join("Cargo.toml"))
        .current_dir(workspace)
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    json.get("target_directory")?.as_str().map(PathBuf::from)
}

/// The `cargo` to run: Cargo's own when it runs `nsh`, else the one on
/// `PATH`.
pub(crate) fn cargo() -> std::ffi::OsString {
    env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

/// Has `cmd`, a build for `triple` (`None`: this machine), compile for the
/// oldest Apple system the app's packages declare
/// ([`AppleMinimums::deployment_target`]), unless `set` says the user set
/// the variable, whose value is kept.
fn set_deployment_target(
    cmd: &mut Command,
    triple: Option<&str>,
    minimums: &AppleMinimums,
    set: impl Fn(&str) -> bool,
) {
    if let Some((name, version)) = minimums.deployment_target(triple)
        && !set(name)
    {
        cmd.env(name, version);
    }
}

/// A build of the generated workspace that is done once: one that links
/// only code that cannot change (the generated workspace and the nshm
/// installed in `~/.nsh/nshms`, each version there written once), so its
/// binary stays right until what produced it changes or the binary goes.
/// Cargo is then not run at all: even a build with nothing to do takes it
/// a moment, and a Cargo that copies its binaries anew each time makes
/// macOS check a new executable's signature on every launch.
///
/// The record (`<workspace>/.built/<package>…`) keeps a fingerprint of
/// this CLI, the workspace's manifests and lock file, the package's
/// generated files, the command line and the environment Cargo reads, and
/// the binary's size, time and content hash. Paths in the record and in
/// what the fingerprint hashes are taken relative to the workspace and to
/// NSH's home, and the binary is checked by content when its time differs,
/// so a `~/.nsh` restored from a CI cache, or under another home, still
/// holds. An app's own crates and nshm from a
/// directory can change at any time: their builds are always Cargo's. So
/// is a build with the app's crates retargeted into `app-crates/`: those
/// manifests name the app's own sources, which nothing here hashes.
struct BuiltOnce {
    record: PathBuf,
    fingerprint: String,
    /// Roots that paths are recorded against, longest first: the
    /// workspace, then NSH's home.
    roots: Vec<(PathBuf, &'static str)>,
}

impl BuiltOnce {
    /// The build of `package` in `workspace` that `cmd` runs, when it
    /// links nothing that can change.
    fn of(workspace: &Path, package: &str, cmd: &Command) -> Option<Self> {
        let home = nsh_bundler::nshm::home();
        Self::of_in(workspace, package, cmd, home.as_deref())
    }

    /// [`Self::of`] with NSH's home `home`.
    fn of_in(workspace: &Path, package: &str, cmd: &Command, home: Option<&Path>) -> Option<Self> {
        use sha2::Digest as _;
        let installed =
            nsh_bundler::nshm::installed_dir().and_then(|d| dunce::canonicalize(d).ok());
        let given = (workspace, home);
        let workspace = dunce::canonicalize(workspace).ok()?;
        if workspace.join("app-crates").exists() {
            return None;
        }
        let home = home.and_then(|h| dunce::canonicalize(h).ok());
        let mut roots = vec![(workspace.clone(), "$WORKSPACE")];
        roots.extend(home.map(|h| (h, "$NSH_HOME")));
        roots.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
        // The command may name the roots as given rather than canonical
        // (macOS's `/var` for `/private/var`, a Windows 8.3 short name):
        // those are the same roots too.
        let mut aliases = roots.clone();
        let given = [(Some(given.0), "$WORKSPACE"), (given.1, "$NSH_HOME")];
        for (path, name) in given {
            if let Some(path) = path.filter(|p| p.is_absolute())
                && !aliases.iter().any(|(p, _)| p == path)
            {
                aliases.push((path.to_path_buf(), name));
            }
        }
        aliases.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
        let portable = |text: &std::ffi::OsStr| relative_to(&aliases, text);
        let mut hash = sha2::Sha256::new();
        hash.update(concat!(env!("CARGO_PKG_VERSION"), "\n").as_bytes());
        // This nsh, by content: another build of it may generate other code.
        let exe = env::current_exe().ok()?;
        hash.update(content_hash(&exe)?.as_bytes());
        for name in ["Cargo.toml", "Cargo.lock"] {
            hash.update(fs::read(workspace.join(name)).ok()?);
        }
        let mut member = None;
        for entry in fs::read_dir(&workspace).ok()?.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            let Ok(text) = fs::read_to_string(&manifest) else {
                continue;
            };
            // Every path a manifest names is generated or installed.
            if !toml_paths(&text)
                .iter()
                .all(|p| fixed_path(&entry.path(), p, &workspace, installed.as_deref()))
            {
                return None;
            }
            let name = text.lines().find_map(|l| toml_string(l.trim(), "name"));
            if name.as_deref() == Some(package) {
                member = Some(entry.path());
            }
        }
        if !toml_paths(&fs::read_to_string(workspace.join("Cargo.toml")).ok()?)
            .iter()
            .all(|p| fixed_path(&workspace, p, &workspace, installed.as_deref()))
        {
            return None;
        }
        hash_dir(&mut hash, &member?).ok()?;
        hash.update(cmd.get_program().as_encoded_bytes());
        for arg in cmd.get_args() {
            hash.update(b"\0");
            hash.update(portable(arg).as_bytes());
        }
        let mut envs: Vec<_> = cmd.get_envs().collect();
        envs.sort();
        for (key, value) in envs {
            hash.update(b"\0");
            hash.update(key.as_encoded_bytes());
            hash.update(b"=");
            hash.update(value.map(portable).unwrap_or_default().as_bytes());
        }
        for (key, value) in env::vars_os() {
            let key_text = key.to_string_lossy();
            let read = key_text.starts_with("CARGO_")
                || key_text.starts_with("RUST")
                || key_text.ends_with("_DEPLOYMENT_TARGET")
                || matches!(&*key_text, "CC" | "CXX" | "CFLAGS" | "CXXFLAGS" | "SDKROOT");
            if read && !cmd.get_envs().any(|(k, _)| k == key) {
                hash.update(b"\0");
                hash.update(key.as_encoded_bytes());
                hash.update(b"=");
                hash.update(portable(&value).as_bytes());
            }
        }
        let fingerprint = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let name: String = cmd
            .get_args()
            .filter_map(|a| a.to_str())
            .filter(|a| !a.contains('/') && !a.contains('\\'))
            .collect::<Vec<_>>()
            .join("-")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        Some(BuiltOnce {
            record: workspace.join(".built").join(format!("{name}.json")),
            fingerprint,
            roots,
        })
    }

    /// The binary this build made, when it still holds.
    fn built(&self) -> Option<PathBuf> {
        let record: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&self.record).ok()?).ok()?;
        if record["fingerprint"].as_str()? != self.fingerprint {
            return None;
        }
        let path = absolute_in(&self.roots, record["binary"].as_str()?);
        if binary_stamp(&path)? == record["stamp"].as_str()? {
            return Some(path);
        }
        // Another time (an archive restored, a copy): the same bytes still
        // hold, and the record takes the new time for next time.
        let hash = record["hash"].as_str()?;
        (content_hash(&path)? == hash).then(|| {
            self.record(&path);
            path
        })
    }

    /// Records that this build made `binary`.
    fn record(&self, binary: &Path) {
        let (Some(stamp), Some(hash)) = (binary_stamp(binary), content_hash(binary)) else {
            return;
        };
        let binary = dunce::canonicalize(binary).unwrap_or_else(|_| binary.to_path_buf());
        let record = serde_json::json!({
            "fingerprint": self.fingerprint,
            "binary": relative_to(&self.roots, binary.as_os_str()),
            "stamp": stamp,
            "hash": hash,
        });
        // A record not written only means Cargo runs next time.
        if let Some(dir) = self.record.parent()
            && fs::create_dir_all(dir).is_ok()
        {
            let _ = fs::write(&self.record, record.to_string());
        }
    }
}

/// A binary's size and modification time: another binary, or none, is
/// another stamp.
fn binary_stamp(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let time = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}:{time}", meta.len()))
}

/// The SHA-256 of a file's content.
fn content_hash(path: &Path) -> Option<String> {
    use sha2::Digest as _;
    let mut hash = sha2::Sha256::new();
    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf).ok()?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// `text` with each of `roots` (longest first) written as its name: the
/// same on every machine, whatever the home.
fn relative_to(roots: &[(PathBuf, &str)], text: &std::ffi::OsStr) -> String {
    let mut text = text.to_string_lossy().into_owned();
    for (root, name) in roots {
        let root = root.to_string_lossy();
        if !root.is_empty() {
            text = text.replace(&*root, name);
        }
    }
    text
}

/// A path recorded by [`relative_to`], on this machine.
fn absolute_in(roots: &[(PathBuf, &str)], text: &str) -> PathBuf {
    for (root, name) in roots {
        if let Some(rest) = text.strip_prefix(name) {
            return PathBuf::from(format!("{}{rest}", root.to_string_lossy()));
        }
    }
    PathBuf::from(text)
}

/// Whether `path`, as the manifest in `dir` names it, is in `workspace` or
/// in the nshm installation `installed`: code that does not change. Read
/// as written: a generated file may not be there yet.
fn fixed_path(dir: &Path, path: &str, workspace: &Path, installed: Option<&Path>) -> bool {
    let mut full = PathBuf::new();
    for part in dir.join(path).components() {
        match part {
            std::path::Component::ParentDir => {
                full.pop();
            }
            std::path::Component::CurDir => {}
            other => full.push(other),
        }
    }
    full.starts_with(workspace) || installed.is_some_and(|d| full.starts_with(d))
}

/// The `path = "…"` values of a manifest.
fn toml_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("path") {
        let key_start = text.len() - rest.len() + i;
        rest = &rest[i + 4..];
        let whole_key = text[..key_start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        if whole_key
            && let Some(value) = rest.trim_start().strip_prefix('=')
            && let Some(value) = value.trim_start().strip_prefix('"')
            && let Some(end) = value.find('"')
        {
            out.push(value[..end].to_owned());
        }
    }
    out
}

/// Feeds the files of a generated directory to `hash`, in order.
fn hash_dir(hash: &mut sha2::Sha256, dir: &Path) -> std::io::Result<()> {
    use sha2::Digest as _;
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    entries.sort();
    for path in entries {
        if path.file_name().is_some_and(|n| n == "target") {
            continue;
        }
        hash.update(path.file_name().unwrap_or_default().as_encoded_bytes());
        if path.is_dir() {
            hash_dir(hash, &path)?;
        } else {
            hash.update(fs::read(&path)?);
        }
    }
    Ok(())
}

/// The target directory of the generated `workspace` ([`RustApp::target_dir`]):
/// `cargo_target_dir` (a relative one against the current directory, as Cargo
/// takes it), else the app's `target`.
fn target_dir(
    workspace: &Path,
    cargo_target_dir: Option<std::ffi::OsString>,
) -> anyhow::Result<PathBuf> {
    if let Some(dir) = cargo_target_dir.filter(|d| !d.is_empty()) {
        let dir = PathBuf::from(dir);
        return Ok(if dir.is_absolute() {
            dir
        } else {
            env::current_dir()?.join(dir)
        });
    }
    let app = workspace
        .parent()
        .and_then(Path::parent)
        .context("the generated workspace is not in an app's .nsh")?;
    Ok(app.join("target"))
}

/// The directory of nsh's crate `name` in the checkout at `source`: the GPUI
/// backend's crates are a workspace of their own, in `crates/gpui`.
fn nsh_crate(source: &Path, name: &str) -> PathBuf {
    match name {
        "nsh-platform-gpui" | "nsh-gpui-host" | "nsh-platform-tizen" => {
            source.join("crates/gpui").join(name)
        }
        _ => source.join("crates").join(name),
    }
}

/// The file in `web-runtime/` an app's web runtime of `kind` is put in;
/// `rust`: a Rust app's. One per kind: the development one goes through
/// wasm-bindgen as it is built and the published one does not
/// (`bindgen::install_linkable`), so neither may replace the other's module
/// or remove its glue (`nsh dev` serves the development one as it finds it).
fn web_runtime_file(kind: crate::runtime::WebKind, rust: bool) -> &'static str {
    match (rust, kind) {
        (true, crate::runtime::WebKind::Browser) => "nsh-rust-browser.wasm",
        (true, crate::runtime::WebKind::Dev) => "nsh-rust-dev.wasm",
        (false, kind) => kind.file(),
    }
}

/// The profile the generated workspace builds release runners with
/// (`nsh package`): `release` with fat LTO over one codegen unit.
const RUNNER_PROFILE: &str = "runner";
/// The directory an Android runtime is written to: a Rust app's library
/// (`rust`) has no development support, and a development session rebuilds
/// it on every change, so it gets a directory of its own — `nsh run` and
/// `nsh package` never invalidate each other's build.
fn android_runtime_dir(rust: bool, dev: bool, development: bool) -> &'static str {
    match (rust, dev, development) {
        // A debug build (`dev`) and a development session's plain-release one
        // never share a directory: alternating them would swap a debug library
        // and a release one in place, rebuilding both each time.
        (true, true, _) => "android-rust-dev",
        (true, false, true) => "android-rust-run",
        (true, false, false) => "android-rust-release",
        // The prebuilt runtime's own library, with development support or not.
        (false, true, _) => "android-dev",
        (false, false, _) => "android-release",
    }
}

/// The profile an Android runtime's library builds with. `nsh package` links
/// a release runner (fat LTO over one codegen unit, minutes to link); a
/// development session rebuilds it on every Rust change, so it builds as
/// plain `release` (`--profile` none), as it did before the runner profile
/// reached Android.
fn android_lib_profile(dev: bool, development: bool) -> Option<&'static str> {
    (!dev && !development).then_some(RUNNER_PROFILE)
}
/// The crates whose code runs on loads and one-off events, not every
/// frame (highlighting a code block, drawing an SVG, decoding an image,
/// checking a signature, a TLS handshake, parsing HTML, translating a
/// shader), which nsh's `Cargo.toml` builds for size in its own release
/// runners: an app's own runner ([`RUNNER_PROFILE`]) builds them the
/// same, or it is larger than the prebuilt one for no speed (#3831).
const SIZE_OPTIMIZED_CRATES: &[&str] = &[
    "syntect",
    "two-face",
    "resvg",
    "usvg",
    "harfrust",
    "fontdb",
    "skrifa",
    "read-fonts",
    "tiny-skia",
    "tiny-skia-path",
    "image",
    "zune-jpeg",
    "zune-core",
    "png",
    "fdeflate",
    "gif",
    "simplecss",
    "flate2",
    "miniz_oxide",
    "imagesize",
    "wuff",
    "brotli-decompressor",
    "ed25519-dalek",
    "curve25519-dalek",
    "sha2",
    "rustls",
    "ring",
    "ureq",
    "html5ever",
    "markup5ever",
    "markup5ever_rcdom",
    "markdown",
    "naga",
    "oxc_sourcemap",
    "nsh-package",
    "nsh-updater",
    "url",
    "idna",
    "cap-std",
    "cap-primitives",
    "quickjs-jit-stdlib",
    "serde_json",
    "chrono",
    "regex-automata",
    "regex-syntax",
    "aho-corasick",
];

/// The [`RUNNER_PROFILE`]'s package tables: [`SIZE_OPTIMIZED_CRATES`] at
/// `opt-level = "s"`, as nsh's `release` profile has them.
fn runner_package_profiles() -> String {
    SIZE_OPTIMIZED_CRATES
        .iter()
        .map(|c| format!("[profile.{RUNNER_PROFILE}.package.{c}]\nopt-level = \"s\"\n"))
        .collect()
}

/// The profile the describing program builds with when the command builds
/// no `dev` program for this machine to share with
/// ([`RustApp::describe_profile`]).
const DESCRIBE_PROFILE: &str = "describe";

/// The profile the app's web runtime of `kind` builds with: `web` for
/// published apps, `web-dev` for development ([`RustApp::web_dev_profile`]).
fn web_profile(kind: crate::runtime::WebKind) -> &'static str {
    match kind {
        crate::runtime::WebKind::Browser => "web",
        crate::runtime::WebKind::Dev => "web-dev",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn retargeted_dependency_keeps_library_name() {
        let dep = serde_json::json!({
            "name": "nsh-platform-android", "req": "^0.8", "rename": null,
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "uses_default_features": false, "optional": false, "features": [],
        });
        let line = super::retargeted_dependency(&dep, &super::Nsh::Registry, None);
        assert!(!line.contains("package"), "{line}");
        assert!(line.contains("default-features = false"), "{line}");
        let renamed = serde_json::json!({
            "name": "serde", "req": "^1", "rename": "serde1",
            "uses_default_features": true, "optional": false, "features": [],
        });
        let line = super::retargeted_dependency(&renamed, &super::Nsh::Registry, None);
        assert!(line.contains("package = \"serde\""), "{line}");
    }

    /// An executable is moved aside to the first free `.old<n>` name, older
    /// copies go, and a failed build puts it back.
    #[test]
    fn executables_move_aside_and_back() {
        use super::{move_aside, put_back};
        let dir = std::env::temp_dir().join(format!("nsh-move-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("host.exe");
        std::fs::write(&exe, "new").unwrap();
        std::fs::write(dir.join("host.old0.exe"), "older").unwrap();
        std::fs::write(dir.join("host.older.exe"), "not ours").unwrap();

        let old = move_aside(&exe).unwrap();
        assert_eq!(old, dir.join("host.old0.exe"));
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "new");
        assert!(!exe.exists());
        assert!(dir.join("host.older.exe").exists());

        put_back(&[(exe.clone(), old.clone())]);
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
        assert!(!old.exists());
        // Nothing to move.
        assert_eq!(move_aside(&dir.join("missing.exe")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows lets a running executable be moved aside, which it does not
    /// let be replaced: a new build can be written while the old one runs.
    #[cfg(windows)]
    #[test]
    fn a_running_executable_moves_aside() {
        use super::move_aside;
        let dir = std::env::temp_dir().join(format!("nsh-move-running-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| "C:\\Windows".into(), std::path::PathBuf::from);
        let exe = dir.join("pinger.exe");
        std::fs::copy(system.join("System32").join("PING.EXE"), &exe).unwrap();
        let mut child = std::process::Command::new(&exe)
            .args(["-n", "10", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(
            std::fs::remove_file(&exe).is_err(),
            "a running executable cannot be deleted"
        );
        let old = move_aside(&exe).expect("moved aside while running");
        std::fs::write(&exe, "new build").unwrap();
        assert!(child.try_wait().unwrap().is_none(), "the old one runs on");
        let _ = child.kill();
        let _ = child.wait();
        assert!(old.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app's runner builds for size the crates nsh's own release
    /// runners do: the list follows nsh's `Cargo.toml`.
    #[test]
    fn runner_profile_optimizes_for_size_what_nsh_does() {
        // A checkout with CRLF line ends (Windows' `core.autocrlf`).
        let manifest = include_str!("../../../Cargo.toml").replace("\r\n", "\n");
        let mut ours: Vec<&str> = manifest
            .split("[profile.release.package.")
            .skip(1)
            .filter_map(|table| {
                let (name, body) = table.split_once("]\n")?;
                body.lines()
                    .next()
                    .is_some_and(|l| l.trim() == "opt-level = \"s\"")
                    .then_some(name)
            })
            .collect();
        ours.sort_unstable();
        let mut theirs = crate::rust_app::SIZE_OPTIMIZED_CRATES.to_vec();
        theirs.sort_unstable();
        assert_eq!(ours, theirs);
        let tables = crate::rust_app::runner_package_profiles();
        assert!(tables.contains("[profile.runner.package.syntect]\nopt-level = \"s\"\n"));
    }

    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
    };

    use super::{
        AppCrate, BuiltOnce, HACK_KEY, Link, Nsh, RootConfig, RustApp, binary_stamp, write,
    };

    /// An app's own `libnsh.so` links as nsh's prebuilt one does: the
    /// generated Android build script passes the same cdylib link arguments
    /// as `nsh-platform-android`'s, packed relocations among them.
    #[test]
    fn android_runtimes_link_as_nsh_s_own() {
        let link_args = |script: &str| -> Vec<String> {
            script
                .lines()
                .filter(|line| line.contains("cargo:rustc-link-arg-cdylib="))
                .map(|line| line.trim().to_owned())
                .collect()
        };
        let generated = link_args(super::ANDROID_BUILD_RS);
        assert_eq!(
            generated,
            link_args(include_str!("../../nsh-platform-android/build.rs"))
        );
        assert!(
            generated
                .iter()
                .any(|arg| arg.contains("-Wl,--pack-dyn-relocs=android\")")),
            "{generated:?}"
        );
    }

    /// A release runner registers `nsh/base`'s core and the parts chosen,
    /// each that needs a feature only with it; all of them is the whole set.
    #[test]
    fn a_runner_s_base_set_has_only_the_parts_chosen() {
        let parts = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            super::base_set_of(&[]),
            "nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part])"
        );
        // No part needs a runner feature: one array, nothing to guard.
        assert_eq!(
            super::base_set_of(&parts(&["menu", "unknown"])),
            "nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part, \
             nsh_base::parts::menu as nsh_base::parts::Part])"
        );
        // One does: it is pushed in a statement, which is where a `#[cfg]`
        // belongs (`#[cfg(..)] x as T` in the array is E0658).
        let set = super::base_set_of(&parts(&["menu", "rich_editor", "unknown"]));
        assert_eq!(
            set,
            "{ #[allow(unused_mut)] let mut parts = \
             vec![nsh_base::parts::core as nsh_base::parts::Part]; \
             parts.push(nsh_base::parts::menu as nsh_base::parts::Part); \
             #[cfg(feature = \"rich-editor\")] \
             parts.push(nsh_base::parts::rich_editor as nsh_base::parts::Part); \
             nsh_base::registry_of(parts) }"
        );
        assert!(!set.contains("text_view"), "{set}");
        // An app that links only a gated part guards every push.
        assert_eq!(
            super::base_set_of(&parts(&["rich_editor"])),
            "{ #[allow(unused_mut)] let mut parts = \
             vec![nsh_base::parts::core as nsh_base::parts::Part]; \
             #[cfg(feature = \"rich-editor\")] \
             parts.push(nsh_base::parts::rich_editor as nsh_base::parts::Part); \
             nsh_base::registry_of(parts) }"
        );
        let all: Vec<String> = super::BASE_PARTS
            .iter()
            .map(|(n, _)| (*n).to_owned())
            .collect();
        assert_eq!(super::base_set_of(&all), "nsh_base::registry()");
    }

    /// [`super::BASE_PARTS`] are `nsh/base`'s parts but the core, with the
    /// features the release runners gate them on (`build.rs`).
    #[test]
    fn base_parts_are_nsh_base_s() {
        let listed: Vec<&str> = super::BASE_PARTS.iter().map(|(n, _)| *n).collect();
        for (name, _) in nsh_base::parts::ALL.iter().filter(|(n, _)| *n != "core") {
            assert!(listed.contains(name), "{name} is not in BASE_PARTS");
        }
        let build = include_str!("../../nsh-macos-app/build.rs");
        for (name, feature) in super::BASE_PARTS {
            let gate = match feature {
                Some(f) => format!("({name:?}, Some({:?}))", f.to_uppercase().replace('-', "_")),
                None => format!("({name:?}, None)"),
            };
            assert!(build.contains(&gate), "build.rs has no {gate}");
        }
    }

    /// An app may depend on any crate nsh publishes; one missing from
    /// `NSH_CRATES` is left on crates.io when nsh's crates are patched to a
    /// checkout or a nightly, and its newer release then asks for a newer
    /// `nsh-base` than the patched one.
    #[test]
    fn every_published_nsh_crate_is_patched() {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut published = Vec::new();
        for dir in [checkout.join("crates"), checkout.join("crates/gpui")] {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(manifest) = std::fs::read_to_string(entry.path().join("Cargo.toml")) else {
                    continue;
                };
                if name.starts_with("nsh-")
                    && name != "nsh-cli"
                    && !manifest.contains("publish = false")
                {
                    published.push(name);
                }
            }
        }
        published.sort();
        let mut patched: Vec<String> = super::NSH_CRATES
            .iter()
            .chain(super::OWN_NSHM)
            .map(|name| name.to_string())
            .collect();
        patched.sort();
        assert_eq!(published, patched);
    }

    /// Serialises the tests that set [`super::RUNNER_FEATURES`].
    static RUNNER_FEATURES_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_linux_development_host_builds_web_views_only_for_an_app_that_makes_one() {
        let _guard = RUNNER_FEATURES_TEST
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let set = |v| *super::DEV_BUNDLE_WEB_VIEW.lock().unwrap() = v;
        let on = ["--features", "nsh-platform-linux/webview"];
        // No development session built the bundle (`nsh test`): kept.
        set(None);
        assert_eq!(super::dev_host_web_view(|| false, || true), on);
        // A bundle that makes none, and Rust code that makes none: left out.
        set(Some(false));
        assert!(super::dev_host_web_view(|| false, || true).is_empty());
        // The app's Rust code may make one.
        assert_eq!(super::dev_host_web_view(|| true, || true), on);
        // The bundle makes one.
        set(Some(true));
        assert_eq!(super::dev_host_web_view(|| false, || true), on);
        // The machine cannot build them.
        assert!(super::dev_host_web_view(|| true, || false).is_empty());
        set(None);
    }

    #[test]
    fn a_release_runner_builds_with_the_chosen_features() {
        let _guard = RUNNER_FEATURES_TEST
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(super::runner_feature_args("nsh-platform-windows").is_empty());
        super::set_runner_features(vec!["js".into(), "net".into(), "svg".into(), "plot".into()]);
        let args = super::runner_feature_args("nsh-platform-windows");
        assert_eq!(
            args,
            ["--no-default-features", "--features", "js,plot,svg,net"]
        );
        // macOS has no `net`; Linux has no `media`, nor Windows `sound`.
        assert_eq!(
            super::runner_feature_args("nsh-platform-macos")[2],
            "js,plot,svg"
        );
        assert_eq!(
            super::runner_feature_args("nsh-platform-linux")[2],
            "js,plot,svg,net"
        );
        // `webview` only when chosen (#2377), `sound` and `media` too.
        super::set_runner_features(vec!["js".into(), "webview".into()]);
        assert_eq!(
            super::runner_feature_args("nsh-platform-linux")[2],
            "js,webview"
        );
        super::set_runner_features(vec!["js".into(), "sound".into(), "media".into()]);
        assert_eq!(
            super::runner_feature_args("nsh-platform-linux")[2],
            "js,sound"
        );
        assert_eq!(
            super::runner_feature_args("nsh-platform-windows")[2],
            "js,media"
        );
        assert_eq!(super::runner_feature_args("nsh-platform-macos")[2], "js");
        super::set_runner_features(vec!["js".into(), "net".into(), "svg".into(), "plot".into()]);
        // Android: a TSX app's own library, trimmed the same way.
        assert_eq!(
            super::runner_feature_args("nsh-platform-android")[2],
            "js,plot,svg"
        );
        *super::RUNNER_FEATURES.lock().unwrap() = None;
    }

    #[test]
    fn a_rust_runner_turns_web_views_on_like_its_package() {
        use crate::runtime::Platform;
        let _guard = RUNNER_FEATURES_TEST
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *super::RUNNER_FEATURES.lock().unwrap() = None;
        // `nsh run`: when the app's code may make a web view (#2706).
        assert_eq!(
            super::rust_runner_web_view(Platform::Linux, || true),
            ["--features", "nsh-platform-linux/webview"]
        );
        assert_eq!(
            super::rust_runner_web_view(Platform::Windows, || true),
            ["--features", "nsh-platform-windows/webview"]
        );
        assert!(super::rust_runner_web_view(Platform::Linux, || false).is_empty());
        // Web views are no feature on macOS.
        assert!(super::rust_runner_web_view(Platform::MacOs, || true).is_empty());
        // A package: what it chose, whatever the scan says.
        super::set_runner_features(vec!["webview".into()]);
        assert_eq!(
            super::rust_runner_web_view(Platform::Linux, || false).len(),
            2
        );
        super::set_runner_features(vec!["js".into()]);
        assert!(super::rust_runner_web_view(Platform::Linux, || true).is_empty());
        *super::RUNNER_FEATURES.lock().unwrap() = None;
    }

    #[test]
    fn rust_runners_turn_on_every_feature_in_development_and_used_ones_in_packages() {
        use crate::runtime::Platform;
        let unused = || -> (Vec<&'static str>, bool) { panic!("development reads no code") };
        // `nsh run`: every feature the platform crate has of the list.
        let dev = super::rust_runner_features(Platform::MacOs, false, unused);
        assert_eq!(dev[0], "--features");
        let all = super::rust_app_platform_features("nsh-platform-macos");
        assert_eq!(
            dev[1],
            all.iter()
                .map(|f| format!("nsh-platform-macos/{f}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(dev[1].contains("nsh-platform-macos/editor"), "{dev:?}");
        let linux = super::rust_runner_features(Platform::Linux, false, unused);
        assert!(
            linux[1].ends_with(
                "nsh-platform-linux/net,nsh-platform-linux/sound,nsh-platform-linux/webp"
            )
        );
        let windows = super::rust_runner_features(Platform::Windows, false, unused);
        assert!(windows[1].ends_with("nsh-platform-windows/net,nsh-platform-windows/webp"));
        // A package: only what the code uses, of what the crate has.
        assert!(super::rust_runner_features(Platform::MacOs, true, || (vec![], true)).is_empty());
        assert_eq!(
            super::rust_runner_features(Platform::MacOs, true, || (
                vec!["plot", "net", "math"],
                true
            )),
            [
                "--features",
                "nsh-platform-macos/math,nsh-platform-macos/plot"
            ]
        );
        assert_eq!(
            super::rust_runner_features(Platform::Linux, true, || (vec![], true)),
            [
                "--features",
                "nsh-platform-linux/sound,nsh-platform-linux/webp"
            ]
        );
        // The WebP decoder whatever the code spells: data names it.
        assert_eq!(
            super::rust_runner_features(Platform::Linux, true, || (vec![], false)),
            ["--features", "nsh-platform-linux/webp"]
        );
        assert_eq!(
            super::rust_runner_features(Platform::Windows, true, || (vec![], false)),
            ["--features", "nsh-platform-windows/webp"]
        );
        // What `nsh.json` keeps, whatever the code spells.
        super::set_rust_kept_features(vec!["math".into(), "js".into()]);
        assert_eq!(
            super::rust_runner_features(Platform::MacOs, true, || (vec![], false)),
            ["--features", "nsh-platform-macos/math"]
        );
        super::set_rust_kept_features(Vec::new());
        assert!(super::rust_runner_features(Platform::Tui, false, unused).is_empty());
    }

    #[test]
    fn rust_code_names_keep_the_features_they_need() {
        let case = |w: &str| super::code_name_features(w).to_vec();
        assert!(case("text").is_empty());
        assert!(case("View").is_empty());
        assert_eq!(case("TextView"), ["highlight", "math"]);
        assert_eq!(case("text_view"), ["highlight", "math"]);
        assert_eq!(case("Editor"), ["editor", "highlight"]);
        assert_eq!(case("diff_view"), ["editor", "highlight"]);
        assert_eq!(
            case("RichEditor"),
            ["rich-editor", "editor", "highlight", "math"]
        );
        assert_eq!(case("gpu_view"), ["shader"]);
        assert_eq!(case("ShaderEffect"), ["shader"]);
        assert_eq!(case("screen_transition"), ["shader"]);
        assert_eq!(case("emoji_picker"), ["emoji-picker"]);
        assert_eq!(case("plot"), ["plot"]);
        assert_eq!(case("Terminal"), ["term"]);
        assert_eq!(case("WebSocket"), ["websocket"]);
        assert_eq!(case("updater"), ["updater"]);
        assert_eq!(case("prompt_for_update"), ["updater"]);
        assert_eq!(case("UpdatePromptOptions"), ["updater"]);
        assert_eq!(case("set_update_presenter"), ["updater"]);
        assert_eq!(case("PackageVersion"), ["updater"]);

        let dir =
            std::env::temp_dir().join(format!("nsh-rust-code-features-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        std::fs::create_dir_all(native.join("src")).unwrap();
        std::fs::create_dir_all(native.join("target")).unwrap();
        std::fs::write(native.join("target/x.rs"), "Terminal::new()").unwrap();
        std::fs::write(
            native.join("src/lib.rs"),
            "fn view() -> View { text(\"hi\") }",
        )
        .unwrap();
        let app = app(&dir, &[("app_native", native.clone())], None);
        assert!(super::rust_code_features(&app).is_empty());
        std::fs::write(
            native.join("src/lib.rs"),
            "use nsh_base::text_view; plot(data)",
        )
        .unwrap();
        assert_eq!(
            super::rust_code_features(&app),
            ["highlight", "math", "plot"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rust_app_platforms_name_only_features_they_have() {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for platform in [
            "nsh-platform-linux",
            "nsh-platform-macos",
            "nsh-platform-windows",
            "nsh-platform-ios",
            "nsh-platform-android",
        ] {
            let manifest = super::nsh_crate(&checkout, platform).join("Cargo.toml");
            let manifest = std::fs::read_to_string(&manifest).unwrap();
            let features: Vec<&str> = super::toml_tables(&manifest)
                .filter(|(table, line)| *table == "features" && !line.starts_with('#'))
                .filter_map(|(_, line)| Some(line.split_once('=')?.0.trim()))
                .collect();
            let named = super::rust_app_platform(platform);
            let (_, list) = named.split_once("features = [").unwrap();
            for feature in list.trim_end_matches(']').split(',') {
                let feature = feature.trim().trim_matches('"');
                assert!(
                    features.contains(&feature),
                    "{platform} has no feature `{feature}`: {named}"
                );
            }
        }
        // HTTP on ureq where `fetch` is not the system's.
        for (platform, net) in [
            ("nsh-platform-linux", true),
            ("nsh-platform-windows", true),
            ("nsh-platform-macos", false),
            ("nsh-platform-ios", false),
            ("nsh-platform-android", false),
        ] {
            let named = super::rust_app_platform(platform);
            assert_eq!(named.contains("\"net\""), net, "{platform}: {named}");
        }
    }

    #[test]
    fn release_libraries_upgrade_old_caches_and_restore_symbols() {
        use std::{
            fs,
            time::{Duration, SystemTime},
        };

        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.nsh")
            .join(format!("strip-cache-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("linked.so");
        let dest = dir.join("libnsh.so");
        let symbols = dir.join("symbols/libnsh.so");
        fs::write(&source, b"complete library").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(old)
            .unwrap();
        // The old CLI copied the complete library after Cargo linked it.
        fs::copy(&source, &dest).unwrap();
        assert!(super::up_to_date(&dest, &source));
        let strip = |_: &Path, to: &Path| -> anyhow::Result<()> {
            fs::write(to, b"stripped library")?;
            Ok(())
        };
        super::install_stripped(&source, &dest, &symbols, strip).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"stripped library");
        assert_eq!(fs::read(&symbols).unwrap(), b"complete library");
        // A complete cache avoids running the NDK again.
        super::install_stripped(&source, &dest, &symbols, |_, _| panic!("cache miss")).unwrap();
        // Losing the symbol backup repairs both artifacts, even with a fresh APK library.
        fs::remove_file(&symbols).unwrap();
        super::install_stripped(&source, &dest, &symbols, strip).unwrap();
        assert_eq!(fs::read(&symbols).unwrap(), b"complete library");
        // A stale backup must also be refreshed.
        fs::File::options()
            .write(true)
            .open(&symbols)
            .unwrap()
            .set_modified(old - Duration::from_secs(60))
            .unwrap();
        super::install_stripped(&source, &dest, &symbols, strip).unwrap();
        assert!(super::up_to_date(&symbols, &source));
        fs::remove_dir_all(dir).unwrap();
    }

    /// #5333: an app's copy of the runtime's classes.dex follows a replaced
    /// runtime even when the new file is dated before the copy.
    #[test]
    fn a_replaced_runtimes_dex_replaces_the_apps_copy() {
        use std::time::{Duration, SystemTime};
        let dir = std::env::temp_dir().join(format!("nsh-dex-copy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let runtime = dir.join("runtime.dex");
        let copy = dir.join("classes.dex");
        fs::write(&runtime, b"0.8.1 classes").unwrap();
        super::install(&runtime, &copy).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"0.8.1 classes");
        // `nsh component add` unpacks the release's file with its build time.
        fs::write(&runtime, b"0.9.0 classes").unwrap();
        let release = SystemTime::now() - Duration::from_secs(86_400);
        fs::File::options()
            .write(true)
            .open(&runtime)
            .unwrap()
            .set_modified(release)
            .unwrap();
        super::install(&runtime, &copy).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"0.9.0 classes");
        fs::remove_dir_all(dir).unwrap();
    }

    /// A build that links only generated code is Cargo's once; one with the
    /// app's crates retargeted into `app-crates/` (manifests that name the
    /// app's own sources) is always Cargo's.
    #[test]
    fn a_retargeted_build_is_always_cargos() {
        let dir = std::env::temp_dir().join(format!("nsh-built-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let member = dir.join("rust-ios");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"rust-ios\"]\n",
        )
        .unwrap();
        std::fs::write(dir.join("Cargo.lock"), "").unwrap();
        std::fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"rust-ios\"\n\n[dependencies]\n\
             app = { path = \"../app-crates/app\" }\n",
        )
        .unwrap();
        let cmd = std::process::Command::new("cargo");
        assert!(super::BuiltOnce::of(&dir, "rust-ios", &cmd).is_some());
        let app = dir.join("app-crates/app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"app\"\n\n[lib]\npath = \"/elsewhere/app/src/lib.rs\"\n",
        )
        .unwrap();
        assert!(super::BuiltOnce::of(&dir, "rust-ios", &cmd).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A new shared build says which of its inputs changed since the
    /// earlier build of the same nshm: nsh, an nshm's version or features,
    /// one added or removed, the Apple minimums.
    #[test]
    fn a_new_shared_build_says_what_changed() {
        let nshm = |p: &str, v: &str, f: &[&str]| {
            (
                p.to_owned(),
                v.to_owned(),
                f.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            )
        };
        let earlier = super::SharedInputs {
            nsh: "0.8.0 (aaaaaaaaa)".into(),
            nshm: vec![
                nshm("nsh-omarchy", "0.3.0", &[]),
                nshm("nsmetry", "0.1.0", &[]),
            ],
            unify: true,
            minimums: "iOS 15.0, macOS 12.0".into(),
        };
        assert!(earlier.changed_since(&earlier).is_empty());
        let now = super::SharedInputs {
            nsh: "0.8.1 (bbbbbbbbb)".into(),
            nshm: vec![
                nshm("nsh-omarchy", "0.4.0", &["blur"]),
                nshm("nsh-oauth2", "0.1.0", &[]),
            ],
            unify: true,
            minimums: "iOS 16.0, macOS 12.0".into(),
        };
        assert_eq!(
            now.changed_since(&earlier),
            [
                "nsh 0.8.0 (aaaaaaaaa) → 0.8.1 (bbbbbbbbb)",
                "nsh-omarchy 0.3.0 → 0.4.0",
                "nsh-omarchy features [] → [blur]",
                "nsh-oauth2 added",
                "nsmetry removed",
                "Apple minimums iOS 15.0, macOS 12.0 → iOS 16.0, macOS 12.0",
            ]
        );
        assert!(now.shares_nshm(&earlier));
        let other = super::SharedInputs {
            nshm: vec![nshm("nsh-icon", "0.2.3", &[])],
            ..earlier
        };
        assert!(!now.shares_nshm(&other));
    }

    /// A record holds when NSH's home moves (a CI cache restored under
    /// another home) and when the binary's time changes but not its bytes;
    /// other bytes are built again.
    #[test]
    fn a_built_record_survives_a_moved_home_and_a_new_time() {
        use std::time::{Duration, SystemTime};
        let base = std::env::temp_dir().join(format!("nsh-built-move-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        // The long form, joined part by part: Windows' temp directory can be
        // an 8.3 short path (`RUNNER~1`), and `join("a/b")` keeps the `/`;
        // either way the paths in the command never match the canonical roots.
        fs::create_dir_all(&base).unwrap();
        let base = dunce::canonicalize(&base).unwrap();
        let setup = |home: &Path| {
            let workspace = home.join("builds").join("abc");
            let member = workspace.join("rust-host");
            (workspace, member)
        };
        let first = base.join("one").join(".nsh");
        let (workspace, member) = setup(&first);
        fs::create_dir_all(&member).unwrap();
        fs::write(
            workspace.join("Cargo.toml"),
            "[workspace]\nmembers = [\"rust-host\"]\n",
        )
        .unwrap();
        fs::write(workspace.join("Cargo.lock"), "").unwrap();
        fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"rust-host\"\n",
        )
        .unwrap();
        let binary = first.join("target").join("debug").join("rust-host");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"host binary").unwrap();
        let command = |home: &Path, workspace: &Path| {
            let mut cmd = Command::new("cargo");
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(workspace.join("Cargo.toml"))
                .args(["-p", "rust-host"])
                .env("CARGO_TARGET_DIR", home.join("target"));
            cmd
        };
        let canon = |p: &Path| dunce::canonicalize(p).unwrap();
        let once = BuiltOnce::of_in(
            &workspace,
            "rust-host",
            &command(&first, &workspace),
            Some(&first),
        )
        .unwrap();
        once.record(&binary);
        let text = fs::read_to_string(&once.record).unwrap();
        assert!(!text.contains(&*base.to_string_lossy()), "{text}");
        assert_eq!(once.built(), Some(canon(&binary)));

        // The whole home elsewhere, the binary with another time.
        let second = base.join("two").join(".nsh");
        fs::create_dir_all(second.parent().unwrap()).unwrap();
        fs::rename(&first, &second).unwrap();
        let (workspace, _) = setup(&second);
        let binary = second.join("target").join("debug").join("rust-host");
        fs::File::options()
            .write(true)
            .open(&binary)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        let once = BuiltOnce::of_in(
            &workspace,
            "rust-host",
            &command(&second, &workspace),
            Some(&second),
        )
        .unwrap();
        assert_eq!(once.built(), Some(canon(&binary)));
        // The record took the new time.
        assert!(
            fs::read_to_string(&once.record)
                .unwrap()
                .contains(&binary_stamp(&binary).unwrap())
        );

        // Other bytes: built again.
        fs::write(&binary, b"other binary").unwrap();
        fs::File::options()
            .write(true)
            .open(&binary)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
        assert_eq!(once.built(), None);
        fs::remove_dir_all(&base).unwrap();
    }

    /// The generated package that links the app's iOS binary takes the
    /// crates' linker arguments from its `build.rs`, one line each.
    #[test]
    fn the_link_arguments_build_script_keeps_each_argument() {
        let dir = std::env::temp_dir().join(format!("nsh-link-args-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        super::write_link_args(
            &dir,
            &[
                "-force_load".to_owned(),
                "libA.a".to_owned(),
                "-Wl,-rpath,/usr/lib/swift".to_owned(),
            ],
            false,
        )
        .unwrap();
        let script = std::fs::read_to_string(dir.join("build.rs")).unwrap();
        assert!(
            script.contains(
                r#"let arguments: &[&str] = &["-force_load", "libA.a", "-Wl,-rpath,/usr/lib/swift"];"#
            ),
            "{script}"
        );
        assert!(
            script.contains("println!(\"cargo:rustc-link-arg-bins={argument}\");"),
            "{script}"
        );
        assert!(!script.contains("sectcreate"), "{script}");
        assert!(!script.contains("simulator.xcent"), "{script}");
        // Enabling simulator entitlements emits rerun-if-changed and
        // `-sectcreate __TEXT __entitlements` using `CARGO_MANIFEST_DIR`.
        super::write_link_args(&dir, &["-ObjC".to_owned()], true).unwrap();
        let script = std::fs::read_to_string(dir.join("build.rs")).unwrap();
        assert!(
            script.contains("println!(\"cargo:rerun-if-changed=simulator.xcent\");"),
            "{script}"
        );
        assert!(script.contains("\"-sectcreate\""), "{script}");
        assert!(script.contains("\"__TEXT\""), "{script}");
        assert!(script.contains("\"__entitlements\""), "{script}");
        assert!(script.contains("env!(\"CARGO_MANIFEST_DIR\")"), "{script}");
        assert!(script.contains("\"-ObjC\""), "{script}");
        // An empty list without simulator entitlements still writes the script:
        // a package that linked arguments before must not keep them.
        super::write_link_args(&dir, &[], false).unwrap();
        let script = std::fs::read_to_string(dir.join("build.rs")).unwrap();
        assert!(!script.contains("let arguments"), "{script}");
        assert!(!script.contains("sectcreate"), "{script}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The generated packages that link the app's iOS binary take the
    /// crates' linker arguments through their `build.rs`, which
    /// [`RustApp::build_with`] writes again before each build.
    #[test]
    fn the_ios_packages_have_a_link_arguments_build_script() {
        let dir =
            std::env::temp_dir().join(format!("nsh-link-args-packages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"app_native\"\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        let app = app(&dir, &[("app_native", native)], None);
        app.write_workspace().unwrap();
        let ws = dir.join(".nsh/rust");
        for (what, expected_kind) in [
            ("ios-host", super::IosBinary::Host),
            ("ios-app", super::IosBinary::App),
        ] {
            let package = app.bin(what);
            let (kind, dir) = app.ios_binary(&ws, &package).unwrap();
            assert_eq!(kind, expected_kind);
            assert!(dir.join("build.rs").is_file(), "{}", dir.display());
        }
        // A binary of another platform links no iOS arguments.
        assert!(app.ios_binary(&ws, &app.bin("linux-host")).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Simulator builds embed a unified `.xcent` in `__TEXT,__entitlements`
    /// with the right bundle ID per package kind, while physical iOS devices
    /// and Mac Catalyst emit zero `-sectcreate` flags and remove stale `.xcent`.
    #[test]
    fn ios_simulator_link_embeds_entitlements_and_isolates_triples() {
        let dir = std::env::temp_dir().join(format!("nsh-sim-entitlements-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        std::fs::create_dir_all(&native).unwrap();
        let mut app = app(&dir, &[("app_native", native)], None);
        app.ios_simulator = super::IosSimulatorConfig {
            app_id: "com.acme.notes".to_owned(),
            entitlements: serde_json::json!({
                "com.apple.security.application-groups": ["group.com.acme.notes"],
                "keychain-access-groups": ["TEAMID.com.acme.shared"]
            })
            .as_object()
            .unwrap()
            .clone(),
            links: Some(serde_json::json!([{ "host": "notes.acme.com" }])),
        };
        let mut meta = crate::module_meta::ModuleMeta::default();
        meta.ios_linker_args.push("-ObjC".to_owned());
        meta.ios_entitlements
            .insert("aps-environment".to_owned(), "development".into());

        // 1. `ios-host` on arm64 simulator uses `com.longbridge.nsh.host`,
        //    ignores `--id` overrides and package-only crate entitlements/links.
        let host_dir = dir.join("ios-host");
        app.prepare_ios_link_in(
            &host_dir,
            super::IosBinary::Host,
            "aarch64-apple-ios-sim",
            Some("com.override.ignored"),
            &meta,
        )
        .unwrap();
        let host_xcent = plist::Value::from_file(host_dir.join("simulator.xcent"))
            .unwrap()
            .into_dictionary()
            .unwrap();
        assert_eq!(
            host_xcent["application-identifier"].as_string(),
            Some("FAKETEAMID.com.longbridge.nsh.host")
        );
        assert_eq!(
            host_xcent["keychain-access-groups"],
            plist::Value::Array(vec![
                "TEAMID.com.acme.shared".into(),
                "FAKETEAMID.com.longbridge.nsh.host".into(),
            ])
        );
        assert_eq!(
            host_xcent["com.apple.security.application-groups"],
            plist::Value::Array(vec!["group.com.acme.notes".into()])
        );
        assert!(!host_xcent.contains_key("aps-environment"));
        assert!(!host_xcent.contains_key("com.apple.developer.associated-domains"));
        let host_script = fs::read_to_string(host_dir.join("build.rs")).unwrap();
        assert!(host_script.contains("cargo:rerun-if-changed=simulator.xcent"));
        assert!(host_script.contains("\"-sectcreate\""));
        assert!(host_script.contains("\"-ObjC\""));

        // 2. `ios-app` on x86_64 simulator uses `--id` override and merges
        //    crate `ios.entitlements` + `links` associated domains.
        let app_dir = dir.join("ios-app");
        app.prepare_ios_link_in(
            &app_dir,
            super::IosBinary::App,
            "x86_64-apple-ios",
            Some("com.acme.override"),
            &meta,
        )
        .unwrap();
        let app_xcent = plist::Value::from_file(app_dir.join("simulator.xcent"))
            .unwrap()
            .into_dictionary()
            .unwrap();
        assert_eq!(
            app_xcent["application-identifier"].as_string(),
            Some("FAKETEAMID.com.acme.override")
        );
        assert_eq!(
            app_xcent["keychain-access-groups"],
            plist::Value::Array(vec![
                "TEAMID.com.acme.shared".into(),
                "FAKETEAMID.com.acme.override".into(),
            ])
        );
        assert_eq!(
            app_xcent["aps-environment"].as_string(),
            Some("development")
        );
        assert_eq!(
            app_xcent["com.apple.developer.associated-domains"],
            plist::Value::Array(vec!["applinks:notes.acme.com".into()])
        );

        // 3. `rust-ios` without `--id` uses `config.id`.
        let rust_dir = dir.join("rust-ios");
        app.prepare_ios_link_in(
            &rust_dir,
            super::IosBinary::RustApp,
            "aarch64-apple-ios-sim",
            None,
            &meta,
        )
        .unwrap();
        let rust_xcent = plist::Value::from_file(rust_dir.join("simulator.xcent"))
            .unwrap()
            .into_dictionary()
            .unwrap();
        assert_eq!(
            rust_xcent["application-identifier"].as_string(),
            Some("FAKETEAMID.com.acme.notes")
        );

        // 4. Device (`aarch64-apple-ios`) and Mac Catalyst (`*-apple-ios-macabi`)
        //    must NEVER embed `-sectcreate` and must delete any stale `.xcent`.
        for non_sim in [
            "aarch64-apple-ios",
            "aarch64-apple-ios-macabi",
            "x86_64-apple-ios-macabi",
        ] {
            // Seed a stale simulator.xcent first.
            app.prepare_ios_link_in(
                &app_dir,
                super::IosBinary::App,
                "aarch64-apple-ios-sim",
                None,
                &meta,
            )
            .unwrap();
            assert!(app_dir.join("simulator.xcent").exists());

            app.prepare_ios_link_in(&app_dir, super::IosBinary::App, non_sim, None, &meta)
                .unwrap();
            assert!(
                !app_dir.join("simulator.xcent").exists(),
                "{non_sim} left simulator.xcent behind"
            );
            let script = fs::read_to_string(app_dir.join("build.rs")).unwrap();
            assert!(
                !script.contains("sectcreate") && !script.contains("simulator.xcent"),
                "{non_sim} emitted simulator entitlements in build.rs:\n{script}"
            );
            assert!(script.contains("\"-ObjC\""), "{non_sim} dropped linkerArgs");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    /// Changing the app's `id`/`--id` or `ios.entitlements` updates
    /// `simulator.xcent` inside the member directory and invalidates
    /// [`BuiltOnce`]'s fingerprint so the binary is re-linked.
    #[test]
    fn built_once_invalidates_when_simulator_entitlements_change() {
        let base =
            std::env::temp_dir().join(format!("nsh-built-once-sim-ent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let member = ws.join("ios-app");
        fs::create_dir_all(&member).unwrap();
        fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nmembers = [\"ios-app\"]\n",
        )
        .unwrap();
        fs::write(ws.join("Cargo.lock"), "").unwrap();
        fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"ios-app\"\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        fs::write(member.join("main.rs"), "fn main() {}\n").unwrap();

        let mut app = app(&base, &[], None);
        app.ios_simulator.app_id = "com.acme.alpha".to_owned();
        let meta = crate::module_meta::ModuleMeta::default();

        let mut cmd = Command::new("cargo");
        cmd.args([
            "build",
            "-p",
            "ios-app",
            "--target",
            "aarch64-apple-ios-sim",
        ]);
        let binary = base.join("ios-app-bin");
        fs::write(&binary, b"binary-v1").unwrap();

        app.prepare_ios_link_in(
            &member,
            super::IosBinary::App,
            "aarch64-apple-ios-sim",
            None,
            &meta,
        )
        .unwrap();
        let once_v1 = BuiltOnce::of_in(&ws, "ios-app", &cmd, None).unwrap();
        once_v1.record(&binary);
        assert_eq!(once_v1.built(), Some(dunce::canonicalize(&binary).unwrap()));

        // Identical inputs keep the cache warm.
        app.prepare_ios_link_in(
            &member,
            super::IosBinary::App,
            "aarch64-apple-ios-sim",
            None,
            &meta,
        )
        .unwrap();
        let once_same = BuiltOnce::of_in(&ws, "ios-app", &cmd, None).unwrap();
        assert_eq!(once_same.fingerprint, once_v1.fingerprint);
        assert_eq!(
            once_same.built(),
            Some(dunce::canonicalize(&binary).unwrap())
        );

        // Changing `--id` updates `simulator.xcent` and invalidates BuiltOnce.
        app.prepare_ios_link_in(
            &member,
            super::IosBinary::App,
            "aarch64-apple-ios-sim",
            Some("com.acme.beta"),
            &meta,
        )
        .unwrap();
        let once_new_id = BuiltOnce::of_in(&ws, "ios-app", &cmd, None).unwrap();
        assert_ne!(once_new_id.fingerprint, once_v1.fingerprint);
        assert_eq!(once_new_id.built(), None);

        // Changing `ios.entitlements` also invalidates BuiltOnce.
        app.ios_simulator.entitlements.insert(
            "com.apple.security.application-groups".to_owned(),
            serde_json::json!(["group.com.acme.alpha"]),
        );
        app.prepare_ios_link_in(
            &member,
            super::IosBinary::App,
            "aarch64-apple-ios-sim",
            None,
            &meta,
        )
        .unwrap();
        let once_new_ent = BuiltOnce::of_in(&ws, "ios-app", &cmd, None).unwrap();
        assert_ne!(once_new_ent.fingerprint, once_v1.fingerprint);
        assert_ne!(once_new_ent.fingerprint, once_new_id.fingerprint);
        assert_eq!(once_new_ent.built(), None);

        let _ = fs::remove_dir_all(&base);
    }

    /// What `nsh.json`'s `"watch"` names is out of the watcher's events.
    #[test]
    fn a_watch_ignore_takes_its_events_out() {
        let dir = std::env::temp_dir().join(format!("nsh-watch-ignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        std::fs::create_dir_all(&native).unwrap();
        let mut app = app(&dir, &[("app_native", native.clone())], None);
        app.watch_ignored = vec![dir.join("vendor"), dir.join("third/jpeg")];
        assert!(app.in_watch_ignore(&dir.join("vendor/lib.rs")));
        assert!(app.in_watch_ignore(&dir.join("third/jpeg/src/lib.rs")));
        // A sibling with a longer name is not inside it.
        assert!(!app.in_watch_ignore(&dir.join("vendors/lib.rs")));
        assert!(!app.in_watch_ignore(&dir.join("third/jpeg-turbo/lib.rs")));
        // The crate's own code stays in.
        assert!(!app.in_watch_ignore(&native.join("src/lib.rs")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The app's Rust code keeps the web view, sound and media features by
    /// the names it spells; what it does not spell leaves them out.
    #[test]
    fn rust_code_keeps_what_it_spells() {
        use crate::native_features::RustCodeUse;
        let dir = std::env::temp_dir().join(format!("nsh-rust-code-use-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        std::fs::create_dir_all(native.join("src")).unwrap();
        // Not the crate's code: its build output and hidden directories.
        std::fs::create_dir_all(native.join("target")).unwrap();
        std::fs::write(native.join("target/x.rs"), "load_sound(); web_view();").unwrap();
        let app = app(&dir, &[("app_native", native.clone())], None);
        let lib = native.join("src/lib.rs");
        let case = |code: &str| {
            std::fs::write(&lib, code).unwrap();
            super::rust_code_use(&app)
        };
        assert_eq!(
            case("fn view() -> View { text(\"hi\") }"),
            RustCodeUse::default()
        );
        // Only the functions, by whole names: a system query naming sound
        // and video devices plays nothing, nor does an icon named `Video` or
        // a variable named `video`.
        assert_eq!(
            case(
                "q(\"Win32_SoundDevice\"); q(\"Win32_VideoController\"); Icon::Video; let video = 1;"
            ),
            RustCodeUse::default()
        );
        assert_eq!(
            case("let s = load_sound(src).await?;"),
            RustCodeUse {
                sound: true,
                media: true,
                ..Default::default()
            }
        );
        assert_eq!(
            case("let p = audio_player(src, PlayerSettings::default());"),
            RustCodeUse {
                media: true,
                ..Default::default()
            }
        );
        assert_eq!(
            case("nsh::video (url)"),
            RustCodeUse {
                media: true,
                ..Default::default()
            }
        );
        assert_eq!(
            case("use nsh_core::prelude::video as clip;"),
            RustCodeUse {
                media: true,
                ..Default::default()
            }
        );
        assert_eq!(
            case("web_view(url)"),
            RustCodeUse {
                web_view: true,
                ..Default::default()
            }
        );
        assert_eq!(
            case("nsh_core::element::gpu_view().renderer(make)"),
            RustCodeUse {
                gpu_view: true,
                ..Default::default()
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An app in `dir` with `crates` (package, directory), built against
    /// this checkout.
    pub(super) fn app(dir: &Path, crates: &[(&str, PathBuf)], root: Option<RootConfig>) -> RustApp {
        let crates: Vec<AppCrate> = crates
            .iter()
            .map(|(package, dir)| AppCrate::new((*package).into(), dir.clone()))
            .collect();
        RustApp {
            workspace: dir.join(".nsh/rust"),
            nsh: Nsh::Source(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")),
            watched: crates.iter().map(|c| c.dir.clone()).collect(),
            watch_ignored: Vec::new(),
            crates,
            root,
            retargeted: false,
            unify: true,
            modules: Vec::new(),
            minimums: crate::apple::AppleMinimums::default(),
            ios_simulator: super::IosSimulatorConfig {
                app_id: "com.example.app".to_owned(),
                ..Default::default()
            },
            shared: false,
        }
    }

    /// A step names one or two crates and counts more, so its line stays
    /// short.
    #[test]
    fn steps_name_two_crates_and_count_more() {
        let dir = Path::new("/app");
        let named = |packages: &[&str]| {
            let crates: Vec<(&str, PathBuf)> = packages.iter().map(|p| (*p, dir.join(p))).collect();
            let app = app(dir, &crates, None);
            (app.crates_what(), app.packages())
        };
        assert_eq!(
            named(&["charts"]),
            ("the Rust crate charts".to_owned(), "charts".to_owned())
        );
        assert_eq!(
            named(&["charts", "storage"]),
            (
                "the Rust crates charts, storage".to_owned(),
                "charts, storage".to_owned()
            )
        );
        assert_eq!(
            named(&["nsh-extra", "nsh-icon", "nsh-icon-lucide", "nsmetry"]),
            ("4 Rust crates".to_owned(), "4 crates".to_owned())
        );
    }

    /// Builds for an Apple system get the deployment target of the app's
    /// packages (the raised one when the app raises it); one the user set
    /// is theirs.
    #[test]
    fn apple_builds_set_the_deployment_target_the_user_has_not() {
        use std::process::Command;

        use crate::apple::AppleMinimums;
        let env = |cmd: &Command, name: &str| {
            cmd.get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
        };
        let ios = "IPHONEOS_DEPLOYMENT_TARGET";
        let default = AppleMinimums::default();
        let mut cmd = Command::new("cargo");
        super::set_deployment_target(&mut cmd, Some("aarch64-apple-ios"), &default, |_| false);
        assert_eq!(env(&cmd, ios).as_deref(), Some(crate::apple::IOS_MINIMUM));

        let raised = AppleMinimums::of(&serde_json::json!({
            "ios": { "infoPlist": { "MinimumOSVersion": "16.4" } }
        }))
        .unwrap();
        let mut cmd = Command::new("cargo");
        super::set_deployment_target(&mut cmd, Some("aarch64-apple-ios-sim"), &raised, |_| false);
        assert_eq!(env(&cmd, ios).as_deref(), Some("16.4"));

        let mut cmd = Command::new("cargo");
        super::set_deployment_target(&mut cmd, Some("aarch64-apple-ios"), &raised, |name| {
            name == ios
        });
        assert!(cmd.get_envs().next().is_none());

        let mut cmd = Command::new("cargo");
        super::set_deployment_target(&mut cmd, Some("wasm32-unknown-unknown"), &raised, |_| false);
        assert!(cmd.get_envs().next().is_none());
    }

    #[test]
    fn describing_alone_builds_with_an_empty_hack() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-web-hack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        write_crate(&native, "app-native", "", "");
        let mut app = app(&dir, &[("app-native", native)], None);
        app.unify = false;
        // A former session on this machine filled the hack.
        let hack = dir.join(".nsh/rust/hack/Cargo.toml");
        std::fs::create_dir_all(hack.parent().unwrap()).unwrap();
        std::fs::write(
            &hack,
            "# Generated by nsh\n[target.'x86_64-unknown-linux-gnu'.dependencies]\nwebkit6 = \"0.6\"\n",
        )
        .unwrap();
        std::fs::write(dir.join(".nsh/rust").join(HACK_KEY), "abc").unwrap();
        app.write_workspace().unwrap();
        let written = std::fs::read_to_string(&hack).unwrap();
        assert!(!written.contains("dependencies"), "{written}");
        // The key no longer names the hack there.
        assert!(!RustApp::hack_is_current(&dir.join(".nsh/rust"), "abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `nsh test` and `nsh check` taking turns: when the features `nsh
    /// test` unifies are none, both write the same hack, so neither
    /// changes it (Cargo works the features out again on every change),
    /// and `nsh test` still finds the hack current for its key. A hack
    /// with dependencies is emptied by `nsh check`, and `nsh test` works
    /// it out again.
    #[test]
    fn check_and_test_write_one_empty_hack() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-hack-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let native = dir.join("native");
        write_crate(&native, "app-native", "", "");
        let mut app = app(&dir, &[("app-native", native)], None);
        app.unify = false;
        let ws = app.workspace.clone();
        let hack = ws.join("hack/Cargo.toml");

        // `nsh test`: nothing to unify.
        app.write_hack(&ws, "abc", "").unwrap();
        let tested = std::fs::read(&hack).unwrap();
        let modified = std::fs::metadata(&hack).unwrap().modified().unwrap();
        // `nsh check`.
        app.write_workspace().unwrap();
        assert_eq!(std::fs::read(&hack).unwrap(), tested);
        assert_eq!(
            std::fs::metadata(&hack).unwrap().modified().unwrap(),
            modified
        );
        assert!(RustApp::hack_is_current(&ws, "abc"));
        // A change to what the hack is worked out from is seen.
        assert!(!RustApp::hack_is_current(&ws, "def"));

        // `nsh test` with features to unify, then `nsh check`.
        app.write_hack(&ws, "abc", "[dependencies]\nlog = \"0.4\"\n")
            .unwrap();
        assert!(RustApp::hack_is_current(&ws, "abc"));
        app.write_workspace().unwrap();
        assert_eq!(std::fs::read(&hack).unwrap(), tested);
        assert!(!RustApp::hack_is_current(&ws, "abc"));

        // The two side by side: `nsh check` empties the hack after `nsh
        // test` wrote it and before `nsh test` wrote its key.
        app.write_hack(&ws, "", "[dependencies]\nlog = \"0.4\"\n")
            .unwrap();
        let filled = std::fs::read_to_string(&hack).unwrap();
        app.write_workspace().unwrap();
        std::fs::write(
            ws.join(HACK_KEY),
            super::hack_key_line("abc", filled.as_bytes()),
        )
        .unwrap();
        assert!(!RustApp::hack_is_current(&ws, "abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `write` leaves a file whose contents are the same alone (Cargo
    /// rebuilds on a newer manifest), and replaces one whose contents
    /// changed with a new file renamed over it, leaving nothing beside it:
    /// a reader opens the former file or the new one, never one being
    /// written.
    #[test]
    fn write_renames_changed_contents_into_place() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-write-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("hack/Cargo.toml");
        write(&path, "[package]\nname = \"one\"\n").unwrap();
        let first = fs::metadata(&path).unwrap();

        write(&path, "[package]\nname = \"one\"\n").unwrap();
        let same = fs::metadata(&path).unwrap();
        assert_eq!(same.modified().unwrap(), first.modified().unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(same.ino(), first.ino());
        }

        // A reader that opened the former file keeps reading it whole.
        #[cfg(unix)]
        let mut former = fs::File::open(&path).unwrap();
        write(&path, "[package]\nname = \"two\"\n").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[package]\nname = \"two\"\n"
        );
        #[cfg(unix)]
        {
            use std::{io::Read as _, os::unix::fs::MetadataExt as _};
            assert_ne!(fs::metadata(&path).unwrap().ino(), first.ino());
            let mut text = String::new();
            former.read_to_string(&mut text).unwrap();
            assert_eq!(text, "[package]\nname = \"one\"\n");
        }
        let names: Vec<_> = fs::read_dir(dir.join("hack"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["Cargo.toml"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rename refused for permission (on Windows, the file held open
    /// without delete sharing) writes the contents in place, as before
    /// `write` renamed; any other failure stays an error. Either way the
    /// partial file is removed.
    #[test]
    fn write_in_place_when_the_rename_is_refused() {
        use std::io::{Error, ErrorKind};
        let dir = std::env::temp_dir().join(format!("nsh-rust-in-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Cargo.toml");
        let partial = dir.join(".Cargo.toml.1-0.partial");
        fs::write(&path, "old").unwrap();

        fs::write(&partial, "new").unwrap();
        let refused = Err(Error::from(ErrorKind::PermissionDenied));
        super::put_in_place(refused, &partial, &path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert!(!partial.exists());

        fs::write(&partial, "newer").unwrap();
        let failed = Err(Error::from(ErrorKind::NotFound));
        let err = super::put_in_place(failed, &partial, &path, "newer").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert!(!partial.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The hack is named after the app's crates: when they change, one
    /// left in the workspace is written again under the new name, or the
    /// other members' dependency on it finds no package.
    #[test]
    fn hack_follows_a_change_of_crates() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-hack-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (one, two) = (dir.join("one"), dir.join("two"));
        write_crate(&one, "app-one", "", "");
        write_crate(&two, "app-two", "", "");
        let before = app(&dir, &[("app-one", one.clone())], None);
        let mut after = app(&dir, &[("app-one", one), ("app-two", two)], None);
        after.unify = false;
        let ws = after.workspace.clone();
        let hack = ws.join("hack/Cargo.toml");
        let name = |app: &RustApp| format!("\nname = {:?}\n", app.bin("hack"));
        assert_ne!(name(&before), name(&after));
        let filled = "[dependencies]\nlog = \"0.4\"\n";

        // The placeholder replaces a filled hack of the former crates...
        before.write_hack(&ws, "abc", filled).unwrap();
        after.write_hack_placeholder(&ws).unwrap();
        let written = std::fs::read_to_string(&hack).unwrap();
        assert!(written.contains(&name(&after)), "{written}");
        assert!(!written.contains("dependencies"), "{written}");
        // ...and keeps one of the current crates.
        after.write_hack(&ws, "abc", filled).unwrap();
        after.write_hack_placeholder(&ws).unwrap();
        assert!(RustApp::hack_is_current(&ws, "abc"));

        // Describing alone rewrites an empty hack of the former crates.
        before.write_hack(&ws, "", "").unwrap();
        after.write_workspace().unwrap();
        let written = std::fs::read_to_string(&hack).unwrap();
        assert!(written.contains(&name(&after)), "{written}");
        assert!(!written.contains(&name(&before)), "{written}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Writes the crate `package` in `dir` with `lib` as its `src/lib.rs`
    /// and `deps` in its `[dependencies]`.
    fn write_crate(dir: &Path, package: &str, lib: &str, deps: &str) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), lib).unwrap();
    }

    #[test]
    fn a_crate_ships_svgs_when_its_assets_hold_one() {
        let dir = std::env::temp_dir().join(format!("nsh-ships-svgs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let crate_dir = dir.join("charts");
        write_crate(&crate_dir, "charts", "pub fn x() {}\n", "");
        let app = AppCrate::new("charts".into(), crate_dir.clone());
        assert!(!app.ships_svgs());

        std::fs::create_dir_all(crate_dir.join("assets/icons")).unwrap();
        std::fs::write(crate_dir.join("assets/icons/dash.svg"), "<svg/>").unwrap();
        assert!(app.ships_svgs());

        // The extension is case-insensitive, and other files don't count.
        std::fs::remove_file(crate_dir.join("assets/icons/dash.svg")).unwrap();
        std::fs::write(crate_dir.join("assets/logo.SVG"), "<svg/>").unwrap();
        assert!(app.ships_svgs());
        std::fs::remove_file(crate_dir.join("assets/logo.SVG")).unwrap();
        std::fs::write(crate_dir.join("assets/icon.png"), "").unwrap();
        assert!(!app.ships_svgs());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crate_declares_nsh_core_when_its_manifest_depends_on_it() {
        let dir = std::env::temp_dir().join(format!("nsh-declares-core-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let crate_dir = dir.join("charts");
        write_crate(&crate_dir, "charts", "", "nsh-core = \"0.8\"\n");
        let app = AppCrate::new("charts".into(), crate_dir.clone());
        assert!(app.declares_nsh_core());

        let plain_dir = dir.join("plain");
        write_crate(&plain_dir, "plain", "", "");
        let plain = AppCrate::new("plain".into(), plain_dir);
        assert!(!plain.declares_nsh_core());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_crates_assets_are_its_code() {
        let mut app = app(
            Path::new("/app"),
            &[("app-native", "/app/native".into())],
            None,
        );
        app.watched.push("/shared/ui".into());
        for (path, rust) in [
            ("/app/native/src/lib.rs", true),
            ("/app/native/src/tests.rs", true),
            ("/app/native/src/tests/mod.rs", true),
            ("/app/native/build.rs", true),
            ("/app/native/Cargo.toml", true),
            ("/app/native/Cargo.lock", false),
            ("/app/native/tests.rs", true),
            ("/app/native/tests_helper/mod.rs", true),
            // `asset!` reads them when the crate builds.
            ("/app/native/assets/logo@2x.png", true),
            ("/app/native/assets/fonts/Script.ttf", true),
            ("/app/native/target/debug/build.rs", false),
            ("/app/native/tests/integration.rs", false),
            ("/app/native/tests/common/mod.rs", false),
            ("/app/native/examples/demo.rs", false),
            ("/app/native/benches/throughput.rs", false),
            ("/app/native/.nsh/rust/test/main.rs", false),
            ("/app/native/.git/hooks/build.rs", false),
            ("/app/native/README.md", false),
            ("/app/App.tsx", false),
            // A local crate the app's crates depend on.
            ("/shared/ui/src/card.rs", true),
            ("/shared/ui/src/tests.rs", true),
            ("/shared/ui/tests/integration.rs", false),
            ("/shared/ui/examples/demo.rs", false),
            ("/shared/ui/benches/throughput.rs", false),
            ("/shared/other.rs", false),
        ] {
            assert_eq!(app.is_rust(Path::new(path)), rust, "{path}");
        }
    }

    #[test]
    fn what_builds_write_in_a_crate_is_not_its_code() {
        let app = app(
            Path::new("/app"),
            &[("app-native", "/app/native".into())],
            None,
        );
        let target = Some(Path::new("/app/native/build-cache"));
        for (path, rust) in [
            ("/app/native/src/lib.rs", true),
            ("/app/native/build-cache/debug/build/out.rs", false),
            ("/app/native/build-cache/Cargo.toml", false),
        ] {
            assert_eq!(app.is_rust_in(Path::new(path), target), rust, "{path}");
        }
    }

    #[test]
    fn android_libraries_are_named_after_the_app() {
        let lib = |package: &str, file: &str| {
            let dir = std::env::temp_dir()
                .join(format!("nsh-rust-android-{package}-{}", std::process::id()));
            let root = RootConfig {
                component: "App".into(),
                appearance: None,
                app_id: None,
                status_bar: None,
                url_schemes: Vec::new(),
                links: None,
                window: None,
                application: None,
                capabilities: None,
                translations: None,
                app_info: "{}".into(),
            };
            let app = app(&dir, &[(package, dir.join("native"))], Some(root));
            app.write_workspace().unwrap();
            let manifest = std::fs::read_to_string(app.workspace.join(file)).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            let at = manifest.find("[lib]\nname = ").expect("a [lib]");
            manifest[at..].lines().nth(1).unwrap().to_owned()
        };
        for file in ["android/Cargo.toml", "rust-android/Cargo.toml"] {
            // Apps sharing CARGO_TARGET_DIR build libraries of their own.
            let (charts, notes) = (lib("charts", file), lib("notes", file));
            assert_ne!(charts, notes, "{file}");
            assert!(charts.contains("charts"), "{file}: {charts}");
        }
    }

    #[test]
    fn rust_is_a_crate_or_a_list_of_them() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-crates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_crate(
            &dir.join("native/charts"),
            "charts",
            "#[native_module(\"app/charts\")]\nfn native(r: &mut Registry) {}\n",
            "",
        );
        write_crate(
            &dir.join("native/storage"),
            "storage",
            "use nsh_core::prelude::*;\n\n#[nsh_core::element::native_module( \"app/storage\" )]\nfn native(r: &mut Registry) {}\n",
            "",
        );
        let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
        let packages = |rust: &str| -> Vec<String> {
            super::crates(&dir, &json(rust))
                .unwrap()
                .into_iter()
                .map(|c| c.package)
                .collect()
        };
        assert_eq!(packages(r#""native/charts""#), ["charts"]);
        assert_eq!(
            packages(r#"["native/charts", "native/storage"]"#),
            ["charts", "storage"]
        );
        let crates = super::crates(&dir, &json(r#"["native/storage"]"#)).unwrap();
        assert_eq!(
            crates[0].dir,
            dunce::canonicalize(dir.join("native/storage")).unwrap()
        );
        assert_eq!(crates[0].name(), "app_storage");
        let error = |rust: &str| super::crates(&dir, &json(rust)).unwrap_err().to_string();
        for bad in ["[]", "1", "[\"native/charts\", 2]", "{}"] {
            assert!(error(bad).contains("a list of them"), "{bad}");
        }
        assert!(error(r#"["native/nothing"]"#).contains("no crate at native/nothing"));
        // The same crate twice, by two paths.
        assert!(
            error(r#"["native/charts", "native/../native/charts"]"#)
                .contains("lists the crate native/charts twice")
        );
        // Two packages of one name (Cargo takes `-` as `_`).
        write_crate(&dir.join("native/charts-2"), "charts", "", "");
        write_crate(&dir.join("native/my-ui"), "my-ui", "", "");
        write_crate(&dir.join("native/my_ui"), "my_ui", "", "");
        let same = error(r#"["native/charts", "native/charts-2"]"#);
        assert!(
            same.contains("native/charts and native/charts-2 are both the package `charts`"),
            "{same}"
        );
        assert!(
            error(r#"["native/my-ui", "native/my_ui"]"#)
                .contains("are the packages `my-ui` and `my_ui`, one name to Cargo")
        );
        // Two crates of one specifier: one import could not tell them apart.
        write_crate(
            &dir.join("native/charts-copy"),
            "charts-copy",
            "#[native_module(\"app/charts\")]\nfn native(r: &mut Registry) {}\n",
            "",
        );
        let same = error(r#"["native/charts", "native/charts-copy"]"#);
        assert!(
            same.contains(
                "native/charts and native/charts-copy both have `#[native_module(\"app/charts\")]`"
            ),
            "{same}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_entry_that_registers_nothing_is_told_apart() {
        // nsmetry 0.1.1's root, as published.
        let nsmetry = "//! nsmetry's native part (`nsmetry/native`), deliberately empty.\n\
             //!\n//! It registers nothing.\n\n\
             use nsh_core::prelude::*;\n\n\
             #[native_module(\"nsmetry/native\")]\n\
             fn native(_registry: &mut Registry) {}\n";
        for empty in [
            nsmetry,
            "#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "#![allow(unused)]\nuse nsh_core::{prelude::*, Registry};\n/* entry */\n\
             #[nsh_core::element::native_module( \"a\" )]\npub fn native(\n    _r: &mut Registry,\n) {\n    // nothing\n}\n",
        ] {
            assert!(super::is_empty_entry(empty), "{empty}");
        }
        for registers in [
            "#[native_module(\"a\")]\nfn native(r: &mut Registry) { r.module::<A>(); }\n",
            "#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\nmod gauge;\n",
            "mod gauge;\n#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n#[native_components]\nfn c() {}\n",
            "use side_effects as _;\n#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "#![cfg(target_os = \"ios\")]\n#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "#[cfg(target_os = \"ios\")]\n#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\nstatic X: u8 = 0;\n",
            "use side_effects::{self as _};\n#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "use acme::Gauge;\n#[native_module(\"a\")]\nfn native(r: &mut Registry) {}\n",
            "#[native_module(\"a\"\nfn native(r: &mut Registry) {}\n",
            "#[native_module(\"a//b\")]\nfn native(r: &mut Registry) {}\nmod x;\n",
            "#[native_module(\"é\")]\nfn native(r: &mut Registry) { é(); }\n",
            "fn native(r: &mut Registry) {}\n",
            "pub fn backend() {}\n",
            "",
        ] {
            assert!(!super::is_empty_entry(registers), "{registers}");
        }
    }

    #[test]
    fn specifiers_and_path_dependencies_come_from_the_crates() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-deps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nsh = dir.join("nsh");
        write_crate(&nsh.join("crates/nsh-core"), "nsh-core", "", "");
        write_crate(&dir.join("shared/base"), "base", "", "");
        write_crate(
            &dir.join("shared/ui"),
            "ui",
            "",
            "base = { version = \"1\", path = '../base' }\n",
        );
        write_crate(
            &dir.join("app/charts"),
            "charts",
            "// #[native_module(\"commented/out\")]\n#[native_module(\"app/charts\")]\nfn native(r: &mut Registry) {}\n",
            &format!(
                "nsh-core = {{ path = {:?} }}\nui = {{ path = \"../../shared/ui\" }}\nlog = \"0.4\"\n\n\
                 [dev-dependencies]\ntest-only = {{ path = \"../test-only\" }}\n",
                nsh.join("crates/nsh-core").to_string_lossy()
            ),
        );
        write_crate(
            &dir.join("app/storage"),
            "storage",
            "",
            "\n[target.'cfg(unix)'.dependencies.ui]\npath = \"../../shared/ui\"\n",
        );
        std::fs::write(
            dir.join("app/storage/Cargo.toml"),
            std::fs::read_to_string(dir.join("app/storage/Cargo.toml")).unwrap()
                + "\n[lib]\npath = \"lib/root.rs\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("app/storage/lib")).unwrap();
        std::fs::write(
            dir.join("app/storage/lib/root.rs"),
            "#[native_module(\"app/storage\")]\nfn native(r: &mut Registry) {}\n",
        )
        .unwrap();
        assert_eq!(
            super::specifier_of(&dir.join("app/charts")).as_deref(),
            Some("app/charts")
        );
        assert_eq!(
            super::specifier_of(&dir.join("app/storage")).as_deref(),
            Some("app/storage")
        );
        assert_eq!(super::specifier_of(&dir.join("shared/ui")), None);
        let crates =
            super::crates(&dir, &serde_json::json!(["app/charts", "app/storage"])).unwrap();
        // The crates, then the local crates they build with (not nsh's, not
        // their dev-dependencies), each once.
        let canonical = |p: &str| dunce::canonicalize(dir.join(p)).unwrap();
        assert_eq!(
            super::watched(&crates, Some(&nsh)),
            [
                canonical("app/charts"),
                canonical("app/storage"),
                canonical("shared/ui"),
                canonical("shared/base"),
            ]
        );
        for (line, value) in [
            ("path = \"../a\"", Some("../a")),
            ("x = { version = \"1\", path = \"../a\" }", Some("../a")),
            ("x = {path='../a'}", Some("../a")),
            ("xpath = \"../a\"", None),
            ("path-x = \"../a\"", None),
            ("x = \"1\"", None),
        ] {
            assert_eq!(super::toml_string(line, "path").as_deref(), value, "{line}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_names_come_from_the_package_table() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-app-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("Cargo.toml");
        std::fs::write(
            &manifest,
            "[workspace]\nname = \"no\"\n\n[package]\nname = \"gallery-native\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        assert_eq!(super::package_name(&manifest).unwrap(), "gallery-native");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rust_app_declares_its_root_theme_and_appearance() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-root-{}", std::process::id()));
        let ws = dir.join(".nsh/rust");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(dir.join("theme.json"), r#"{ "name": "t", "colors": {} }"#).ok();
        let config = |json: &str| serde_json::from_str::<serde_json::Value>(json).unwrap();
        let root = super::root_config(
            &dir,
            &config(r#"{ "root": "shell::Gallery", "appearance": "dark" }"#),
            &ws,
            None,
        )
        .unwrap();
        assert_eq!(root.component, "shell::Gallery");
        assert_eq!(root.appearance.as_deref(), Some("dark"));
        // `"system"` is the system's appearance: nothing to set.
        let root = super::root_config(
            &dir,
            &config(r#"{ "root": "App", "appearance": "system" }"#),
            &ws,
            None,
        )
        .unwrap();
        assert_eq!(root.appearance, None);
        for bad in [
            r#"{ "root": "my app" }"#,
            r#"{ "root": "App<T>" }"#,
            r#"{ "root": 1 }"#,
        ] {
            assert!(
                super::root_config(&dir, &config(bad), &ws, None).is_err(),
                "{bad}"
            );
        }
        // A value of a newer NSH (or a typo) is warned of and left out.
        let root = super::root_config(
            &dir,
            &config(r#"{ "root": "App", "appearance": "dim" }"#),
            &ws,
            None,
        )
        .unwrap();
        assert_eq!(root.appearance, None);
        let root = super::root_config(
            &dir,
            &config(r#"{ "root": "App", "statusBar": { "foreground": "light" } }"#),
            &ws,
            None,
        )
        .unwrap();
        assert_eq!(
            root.status_bar.as_deref(),
            Some(r#"{"foreground":"light"}"#)
        );
        for bad in [
            r#""light""#,
            r#"{ "foreground": "dim" }"#,
            r#"{ "hidden": "yes" }"#,
        ] {
            let json = format!(r#"{{ "root": "App", "statusBar": {bad} }}"#);
            assert!(
                super::root_config(&dir, &config(&json), &ws, None).is_ok(),
                "{bad}"
            );
        }
        let code = super::root_fn(
            "#[cfg(x)]\n",
            "app_native",
            &super::RootConfig {
                component: "App".into(),
                appearance: Some("dark".into()),
                app_id: Some("com.example.app".into()),
                status_bar: Some(r#"{"foreground":"light","hidden":false}"#.into()),
                url_schemes: vec!["myapp".into()],
                links: Some(r#"{"links":[{"host":"example.com","paths":["/orders/*"]}]}"#.into()),
                window: Some(
                    r#"{"defaultSize":{"width":900,"height":600},"title":"Notes"}"#.into(),
                ),
                application: Some(r#"{"quitMode":"platform"}"#.into()),
                capabilities: None,
                translations: None,
                app_info: "{}".into(),
            },
        );
        for line in [
            "#[cfg(x)]\nfn app_root() -> nsh_core::element::Root {",
            "nsh_core::element::Root::of::<app_native::App>()",
            ".appearance(nsh_core::element::Appearance::Dark)",
            ".application_json(",
            ".main_window_json(",
            ".status_bar(",
            ".app_id(\"com.example.app\")",
            ".url_schemes([\"myapp\"])",
            r#".links_json("{\"links\":[{\"host\":\"example.com\",\"paths\":[\"/orders/*\"]}]}")"#,
            r#".app_info_json("{}")"#,
            ".status_bar(nsh_core::StatusBarSetting::default().foreground(nsh_core::StatusBarStyle::Light).hidden(false))",
            r#".main_window_json("{\"defaultSize\":{\"width\":900,\"height\":600},\"title\":\"Notes\"}")"#,
        ] {
            assert!(code.contains(line), "no {line:?} in\n{code}");
        }
        // The web links, then the schemes, which `links_json` would reset.
        assert!(
            code.find(".links_json(") < code.find(".url_schemes("),
            "{code}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rust_app_reports_nsh_jsons_or_its_packages_identity() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-app-info-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |json: &str, package| {
            std::fs::write(dir.join("nsh.json"), json).unwrap();
            let config = serde_json::from_str(json).unwrap();
            let info = super::app_info_json(&dir, &config, package, None).unwrap();
            serde_json::from_str::<serde_json::Value>(&info).unwrap()
        };
        let json = r#"{ "root": "App", "id": "com.example.orders", "name": "Orders", "version": "2.1.0" }"#;
        // In development: `nsh.json`'s, as a TSX app's `appInfo()` reports it.
        assert_eq!(
            read(json, None),
            serde_json::json!({
                "id": "com.example.orders", "name": "Orders", "version": "2.1.0", "build": null,
                "development": true,
            })
        );
        // A package's, its flags first.
        let flags = super::PackageIdentity {
            version: Some("3.0.0".into()),
            build: Some(9),
            ..Default::default()
        };
        assert_eq!(
            read(json, Some(flags)),
            serde_json::json!({
                "id": "com.example.orders", "name": "Orders", "version": "3.0.0", "build": 9,
                "development": false,
            })
        );
        // With the package writers' defaults where nothing gives them.
        let info = read(
            r#"{ "root": "App", "id": "com.example.orders", "name": "Orders" }"#,
            Some(super::PackageIdentity::default()),
        );
        assert_eq!(info["version"], "1.0.0");
        assert_eq!(info["build"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_android_rust_root_uses_the_platform_identity() {
        use nsh_core::platform::Os;
        let dir = std::env::temp_dir().join(format!("nsh-rust-android-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = r#"{ "root": "App", "id": "com.acme.notes-app.2x" }"#;
        std::fs::write(dir.join("nsh.json"), config).unwrap();
        let config = serde_json::from_str(config).unwrap();
        for (target, id) in [
            (Os::Android, "com.acme.notes_app.a2x"),
            (Os::Ios, "com.acme.notes-app.2x"),
        ] {
            let root = super::root_config(&dir, &config, &dir, Some(target)).unwrap();
            assert_eq!(root.app_id.as_deref(), Some(id));
            let info: serde_json::Value = serde_json::from_str(&root.app_info).unwrap();
            assert_eq!(info["id"], id);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rust_app_declares_its_capabilities() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-caps-{}", std::process::id()));
        let ws = dir.join(".nsh/rust");
        std::fs::create_dir_all(&ws).unwrap();
        let config = |json: &str| serde_json::from_str::<serde_json::Value>(json).unwrap();
        let root = super::root_config(&dir, &config(r#"{ "root": "App" }"#), &ws, None).unwrap();
        assert_eq!(root.capabilities, None);
        // What this NSH does not know is not granted; the rest is kept.
        let root = super::root_config(
            &dir,
            &config(
                r#"{ "root": "App", "capabilities": { "openUrl": { "schemes": ["https"] }, "bluetooth": true } }"#,
            ),
            &ws,
            None,
        )
        .unwrap();
        let json = root.capabilities.clone().unwrap();
        let read = nsh_core::access::Capabilities::from_json(&config(&json)).unwrap();
        let expected = nsh_core::access::Capabilities::from_json(&config(
            r#"{ "openUrl": { "schemes": ["https"] } }"#,
        ))
        .unwrap();
        assert_eq!(read, expected);
        let code = super::root_fn("", "app_native", &root);
        assert!(
            code.contains(&format!(".capabilities_json({json:?})")),
            "{code}"
        );
        // A declaration that is no object grants nothing.
        let root = super::root_config(
            &dir,
            &config(r#"{ "root": "App", "capabilities": 1 }"#),
            &ws,
            None,
        )
        .unwrap();
        let read = nsh_core::access::Capabilities::from_json(&config(&root.capabilities.unwrap()))
            .unwrap();
        assert_eq!(read, nsh_core::access::Capabilities::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rust_app_s_runners_take_the_features_its_crates_turn_on() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-features-{}", std::process::id()));
        let native = dir.join("native");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"app-native\"\n\n[dependencies]\n\
             nsh-base = { version = \"0.8\", default-features = false }\n\n\
             [target.'cfg(target_os = \"android\")'.dependencies]\n\
             nsh-platform-android = { version = \"0.8\", default-features = false, features = [\"svg\"] }\n\n\
             [dev-dependencies]\nnsh-platform-linux = \"0.8\"\n",
        )
        .unwrap();
        assert!(super::declares(&native, "nsh-base"));
        assert!(super::declares(&native, "nsh-platform-android"));
        // Dev dependencies are not in a package.
        assert!(!super::declares(&native, "nsh-platform-linux"));
        let app = app(&dir, &[("app-native", native.clone())], None);
        // Cargo adds features: the runner names none of its own (#3961).
        let android = app.rust_platform_keys("nsh-platform-android");
        assert_eq!(android, ", default-features = false");
        assert_eq!(app.rust_base_keys(), ", default-features = false");
        // A platform crate the app does not name keeps all but `js`.
        assert_eq!(
            app.rust_platform_keys("nsh-platform-linux"),
            super::rust_app_platform("nsh-platform-linux")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rust_app_gets_runners_without_js() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-runners-{}", std::process::id()));
        let app = app(
            &dir,
            &[("app-native", dir.join("native"))],
            Some(super::RootConfig {
                component: "App".into(),
                appearance: None,
                app_id: None,
                status_bar: None,
                url_schemes: Vec::new(),
                links: None,
                window: None,
                application: None,
                capabilities: None,
                translations: None,
                app_info: "{}".into(),
            }),
        );
        app.write_workspace().unwrap();
        app.write_web_lib(&app.workspace, &[]).unwrap();
        app.write_rust_web_lib(&app.workspace, &[]).unwrap();
        let read = |file: &str| std::fs::read_to_string(app.workspace.join(file)).unwrap();
        let manifest = read("Cargo.toml");
        assert!(manifest.contains("\"rust-linux\", \"rust-macos\", \"rust-windows\", \"rust-ios\", \"rust-android\", \"rust-web\", \"rust-app\"]"), "{manifest}");
        for (dir, lib, platform) in [
            ("rust-linux", "nsh-linux-app", "nsh-platform-linux"),
            ("rust-macos", "nsh-macos-app", "nsh-platform-macos"),
            ("rust-windows", "nsh-windows-app", "nsh-platform-windows"),
            ("rust-ios", "nsh-ios-app", "nsh-platform-ios"),
        ] {
            let cargo = read(&format!("{dir}/Cargo.toml"));
            // No `js`: the runner links no QuickJS.
            assert!(cargo.contains(&format!("{lib} = {{ path =")), "{cargo}");
            assert!(
                cargo.contains(&format!("{platform} = {{ path =")),
                "{cargo}"
            );
            assert_eq!(
                cargo.matches("default-features = false").count(),
                2,
                "{cargo}"
            );
            let main = read(&format!("{dir}/main.rs"));
            assert!(
                main.contains(&format!("{}::run_rust(app_root())", lib.replace('-', "_"))),
                "{main}"
            );
            assert!(
                main.contains("nsh_core::element::Root::of::<app_app_native::App>()"),
                "{main}"
            );
        }
        // Optional platform features come from the app, not its runner.
        assert!(!read("rust-linux/Cargo.toml").contains("webview"));
        // `net` only on the platform crates that have it: a feature a crate
        // lacks fails the resolution of the whole workspace.
        for (dir, net) in [
            ("rust-linux", true),
            ("rust-windows", true),
            ("rust-macos", false),
            ("rust-ios", false),
            ("rust-android", false),
        ] {
            let cargo = read(&format!("{dir}/Cargo.toml"));
            assert_eq!(cargo.contains("\"net\""), net, "{cargo}");
        }
        let android = read("rust-android/lib.rs");
        assert!(android.contains("nsh::main!(app_root());"), "{android}");
        assert!(android.contains("nsh::ui_sets!(vec![nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part])"), "{android}");
        assert!(!android.contains("nsh_base::registry()"), "{android}");
        assert!(read("rust-android/Cargo.toml").contains("default-features = false"));
        // A TSX app's Android library names its features itself: all by
        // default, so `nsh package` can turn off those it does not use.
        let lib = read("android/Cargo.toml");
        assert_eq!(lib.matches("default-features = false").count(), 2, "{lib}");
        assert!(
            lib.contains("plot = [\"nsh-platform-android/plot\"]"),
            "{lib}"
        );
        assert!(lib.contains("default = [\"js\", \"shader\""), "{lib}");
        let web = read("rust-web/lib.rs");
        // Only `nsh/base`'s core part: the root makes the components it uses
        // by type, so the module links those and no others.
        assert!(web.contains("nsh_platform_web::rust_app!(vec![nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part]), set_app_app_native()], app_root());"), "{web}");
        assert!(!web.contains("nsh_base::registry()"), "{web}");
        assert!(read("rust-web/Cargo.toml").contains("default-features = false"));
        // Linkable for `nsh package`, as the TSX app's runtime.
        assert!(read("rust-web/Cargo.toml").contains("linkable = [\"nsh-platform-web/linkable\"]"));
        assert!(read("rust-web/build.rs").contains("-zstack-size=8388608"));
        // Its headless runner opens the root for the tests.
        let test = read("test/main.rs");
        assert!(test.contains("nsh_testing::runner(vec![nsh_base::registry(), set_app_app_native()], Some(app_root))"), "{test}");
        assert!(
            test.contains("nsh_core::element::Root::of::<app_app_native::App>()"),
            "{test}"
        );
        // Platforms outside NSH start the root and sets of `nsh_rust_app`.
        let rust_app = read("rust-app/lib.rs");
        assert!(rust_app.contains("pub fn ui_sets() -> Vec<nsh_core::element::Registry> {\n    vec![nsh_base::registry(), set_app_app_native()]\n}"), "{rust_app}");
        assert!(rust_app.contains("pub fn app_ui_sets() -> Vec<nsh_core::element::Registry> {\n    vec![set_app_app_native()]\n}"), "{rust_app}");
        assert!(
            rust_app.contains("pub fn root() -> nsh_core::element::Root {\n    app_root()\n}"),
            "{rust_app}"
        );
        assert!(
            rust_app.contains("nsh_core::element::Root::of::<app_app_native::App>()"),
            "{rust_app}"
        );
        assert!(read("rust-app/Cargo.toml").contains("name = \"nsh_rust_app\""));
        // GPUI has no runner: a Rust app is embedded in GPUI apps instead.
        app.gpui_workspace().unwrap();
        assert!(!read("gpui/Cargo.toml").contains("rust-gpui"));
        // Its development hosts run the root when a test session says so
        // (`nsh test --target`); its release runners are the `rust-*` ones.
        for (dir, platform) in [
            ("linux-host", "nsh_platform_linux"),
            ("macos-host", "nsh_platform_macos"),
            ("windows-host", "nsh_platform_windows"),
            ("ios-host", "nsh_platform_ios"),
            ("gpui/gpui-host", "nsh_platform_gpui"),
        ] {
            let main = read(&format!("{dir}/main.rs"));
            assert!(
                main.contains(&format!("{platform}::set_root(app_root);")),
                "{main}"
            );
            assert!(
                main.contains("nsh_core::element::Root::of::<app_app_native::App>()"),
                "{main}"
            );
        }
        assert!(!read("macos-app/main.rs").contains("set_root"));
        let android = read("android/lib.rs");
        assert!(android.contains("nsh::root!(app_root());"), "{android}");
        let web = read("web/lib.rs");
        assert!(web.contains("nsh_platform_web::rust_app!(vec![nsh_base::registry(), set_app_app_native()], app_root());"), "{web}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A set made of parts (`#[native_module]`) has a gate per
    /// part in the web runtime, each naming its part's function alone, and
    /// no function for the whole set; a set of one function keeps its one
    /// gate.
    #[test]
    fn the_web_runtime_gates_a_set_made_of_parts_part_by_part() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-web-parts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = app(
            &dir,
            &[("ui", dir.join("ui")), ("app-storage", dir.join("storage"))],
            None,
        );
        app.write_workspace().unwrap();
        // Written once the app is described: not before.
        assert!(!app.workspace.join("web/lib.rs").exists());
        let part = |name: &str, exports: &[&str]| {
            let mut part = super::PartDescription::default();
            part.name = name.to_owned();
            part.exports = exports.iter().map(|e| (*e).to_owned()).collect();
            part
        };
        let described = [
            crate::web::AppSet {
                specifier: "app_ui".to_owned(),
                parts: vec![
                    part("button", &["Button"]),
                    part("date_picker", &["DatePicker"]),
                    // Named by a keyword.
                    part("type", &["Type"]),
                ],
                ..crate::web::AppSet::default()
            },
            crate::web::AppSet {
                specifier: "app_app_storage".to_owned(),
                ..crate::web::AppSet::default()
            },
        ];
        app.write_web_lib(&app.workspace, &described).unwrap();
        let lib = std::fs::read_to_string(app.workspace.join("web/lib.rs")).unwrap();
        let wasm = "#[cfg(target_arch = \"wasm32\")]\n";
        for line in [
            // Each with its place among the set's parts.
            format!(
                "{wasm}nsh_platform_web::ui_set_part!(nsh_ui_set_app_ui__button, \"app_ui\", \"button\", 0, app_ui::__nsh_native_part_button);\n"
            ),
            format!(
                "{wasm}nsh_platform_web::ui_set_part!(nsh_ui_set_app_ui__date_picker, \"app_ui\", \"date_picker\", 1, app_ui::__nsh_native_part_date_picker);\n"
            ),
            format!(
                "{wasm}nsh_platform_web::ui_set_part!(nsh_ui_set_app_ui__type, \"app_ui\", \"type\", 2, app_ui::__nsh_native_part_type);\n"
            ),
            format!(
                "{wasm}nsh_platform_web::ui_set!(nsh_ui_set_app_app_storage, set_app_app_storage());\n"
            ),
            format!("{wasm}fn set_app_app_storage() -> nsh_core::element::Registry {{"),
        ] {
            assert!(lib.contains(&line), "no {line:?} in\n{lib}");
        }
        // The whole set's gate and function would link every part.
        assert!(!lib.contains("nsh_ui_set_app_ui,"), "{lib}");
        assert!(!lib.contains("set_app_ui()"), "{lib}");
        // Only sets made of parts: no function for a set, nor nsh's stand-in.
        let ui = super::RustApp {
            crates: vec![AppCrate::new("ui".into(), dir.join("ui"))],
            ..app
        };
        ui.write_web_lib(&ui.workspace, &described[..1]).unwrap();
        let lib = std::fs::read_to_string(ui.workspace.join("web/lib.rs")).unwrap();
        assert!(!lib.contains("fn set_app_"), "{lib}");
        assert!(!lib.contains("no_native_module"), "{lib}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Rust app's web runtime registers a set made of parts through a
    /// gate per part, as the TSX runtime does, and tells the runtime which
    /// components those parts register, so that one made by name loads its
    /// part when first made; a set of one function stays in the sets it
    /// starts with.
    #[test]
    fn a_rust_app_s_web_runtime_gates_a_set_made_of_parts() {
        let dir =
            std::env::temp_dir().join(format!("nsh-rust-web-root-parts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = app(
            &dir,
            &[("ui", dir.join("ui")), ("app-storage", dir.join("storage"))],
            Some(super::RootConfig {
                component: "App".into(),
                appearance: None,
                app_id: None,
                status_bar: None,
                url_schemes: Vec::new(),
                links: None,
                window: None,
                application: None,
                capabilities: None,
                translations: None,
                app_info: "{}".into(),
            }),
        );
        app.write_workspace().unwrap();
        // Written once the app is described: not before.
        assert!(!app.workspace.join("rust-web/lib.rs").exists());
        let part = |name: &str, exports: &[&str], set_level: bool| {
            let mut part = super::PartDescription::default();
            part.name = name.to_owned();
            part.exports = exports.iter().map(|e| (*e).to_owned()).collect();
            part.set_level = set_level;
            part
        };
        let described = [
            crate::web::AppSet {
                specifier: "app_ui".to_owned(),
                parts: vec![
                    part("__set", &[], true),
                    part("App", &["App"], false),
                    part("Editor", &["Editor"], false),
                ],
                ..crate::web::AppSet::default()
            },
            crate::web::AppSet {
                specifier: "app_app_storage".to_owned(),
                ..crate::web::AppSet::default()
            },
        ];
        // Built with the feature that loads them.
        assert!(app.write_rust_web_lib(&app.workspace, &described).unwrap());
        let manifest = std::fs::read_to_string(app.workspace.join("rust-web/Cargo.toml")).unwrap();
        assert!(
            manifest.contains("app-parts = [\"nsh-platform-web/rust-app-parts\"]"),
            "{manifest}"
        );
        let lib = std::fs::read_to_string(app.workspace.join("rust-web/lib.rs")).unwrap();
        let wasm = "#[cfg(target_arch = \"wasm32\")]\n";
        for line in [
            format!("{wasm}nsh_platform_web::rust_app!(rust_web_sets(), app_root());\n"),
            // The core part and the set of one function; not `app_ui`.
            "    vec![nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part]), set_app_app_storage()]\n".to_owned(),
            // Not the root (`App`): the app makes it by type.
            "    nsh_platform_web::ui_set_parts_on_demand(&[\n        (\"Editor\", \"nsh_ui_set_app_ui__Editor\"),\n    ]);\n".to_owned(),
            format!(
                "{wasm}nsh_platform_web::ui_set_part!(nsh_ui_set_app_ui____set, \"app_ui\", \"__set\", 0, app_ui::__nsh_native_part___set);\n"
            ),
            format!(
                "{wasm}nsh_platform_web::ui_set_part!(nsh_ui_set_app_ui__Editor, \"app_ui\", \"Editor\", 2, app_ui::__nsh_native_part_Editor);\n"
            ),
            format!("{wasm}fn set_app_app_storage() -> nsh_core::element::Registry {{"),
            "nsh_core::element::Root::of::<app_ui::App>()".to_owned(),
        ] {
            assert!(lib.contains(&line), "no {line:?} in\n{lib}");
        }
        // The whole set's function would link every part.
        assert!(!lib.contains("fn set_app_ui()"), "{lib}");
        assert!(!lib.contains("set_app_ui(),"), "{lib}");
        // Undescribed, only sets of one function, or a set whose only
        // component in a part of its own is the root: as before, with
        // nothing to load on demand.
        let root_only = [crate::web::AppSet {
            specifier: "app_ui".to_owned(),
            parts: vec![part("__set", &[], true), part("App", &["App"], false)],
            ..crate::web::AppSet::default()
        }];
        for described in [&[][..], &root_only] {
            assert!(!app.write_rust_web_lib(&app.workspace, described).unwrap());
            let lib = std::fs::read_to_string(app.workspace.join("rust-web/lib.rs")).unwrap();
            assert!(lib.contains("nsh_platform_web::rust_app!(vec![nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part]), set_app_ui(), set_app_app_storage()], app_root());"), "{lib}");
            assert!(!lib.contains("ui_set_parts_on_demand"), "{lib}");
            assert!(!lib.contains("ui_set_part!"), "{lib}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tsx_app_has_no_rust_runners() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-tsx-{}", std::process::id()));
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        // No `rust-*` members (paths may hold the word: a checkout in
        // `yf-rust-exports`).
        assert!(!manifest.contains("\"rust-"), "{manifest}");
        assert!(!app.workspace.join("rust-web").exists());
        // Its headless runner runs the bytecode the CLI compiles for it.
        let test = std::fs::read_to_string(app.workspace.join("test/main.rs")).unwrap();
        assert!(
            test.contains(
                "nsh_testing::runner(vec![nsh_base::registry(), set_app_app_native()], None)"
            ) && !test.contains("app_root"),
            "{test}"
        );
        let cargo = std::fs::read_to_string(app.workspace.join("test/Cargo.toml")).unwrap();
        assert!(cargo.contains("features = [\"js\"]"), "{cargo}");
        assert!(
            cargo.lines().any(|line| line.starts_with("nsh-base = ")
                && line.contains("features = [\"emoji-picker\"]")),
            "{cargo}"
        );
        assert!(super::is_root(Path::new("/app/nsh.json")));
        assert!(!super::is_root(Path::new("/app/App.tsx")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app crate on `nsh-platform-linux` (a native entry of its own), in
    /// a workspace whose Linux host turns on the platform's `webview`:
    /// `nsh test` builds the describing program and the headless runner
    /// with the hack, and neither may need WebKitGTK.
    #[test]
    fn the_hack_leaves_the_hosts_web_views_out() {
        let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
        let metadata = serde_json::json!({
            "workspace_members": ["describe", "hack", "linux-host"],
            "packages": [
                { "id": "describe", "name": "app-describe", "version": "0.0.0", "source": null, "manifest_path": "/ws/describe/Cargo.toml" },
                { "id": "hack", "name": "app-hack", "version": "0.0.0", "source": null, "manifest_path": "/ws/hack/Cargo.toml" },
                { "id": "linux-host", "name": "app-linux-host", "version": "0.0.0", "source": null, "manifest_path": "/ws/linux-host/Cargo.toml" },
                { "id": "native", "name": "app-native", "version": "0.1.0", "source": null, "manifest_path": "/app/native/Cargo.toml" },
                {
                    "id": "linux", "name": "nsh-platform-linux", "version": "0.5.0", "source": null,
                    "manifest_path": "/nsh/crates/nsh-platform-linux/Cargo.toml",
                    "features": { "math": [], "webview": ["dep:webkit6"], "video": ["dep:gstreamer"] },
                    "dependencies": [
                        { "name": "gtk4", "rename": "gtk", "optional": false },
                        { "name": "webkit6", "rename": null, "optional": true },
                        { "name": "gstreamer", "rename": null, "optional": true }
                    ]
                },
                { "id": "gtk", "name": "gtk4", "version": "0.11.5", "source": crates_io, "manifest_path": "/r/Cargo.toml" },
                { "id": "gst", "name": "gstreamer", "version": "0.24.0", "source": crates_io, "manifest_path": "/r/Cargo.toml" },
                { "id": "webkit", "name": "webkit6", "version": "0.6.1", "source": crates_io, "manifest_path": "/r/Cargo.toml" },
                { "id": "soup", "name": "soup3", "version": "0.9.0", "source": crates_io, "manifest_path": "/r/Cargo.toml" }
            ],
            "resolve": { "nodes": [
                { "id": "describe", "features": [], "deps": [
                    { "pkg": "native", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "hack", "dep_kinds": [{ "kind": null }] }
                ] },
                { "id": "hack", "features": [], "deps": [] },
                { "id": "linux-host", "features": [], "deps": [{ "pkg": "linux", "dep_kinds": [{ "kind": null }] }] },
                { "id": "native", "features": [], "deps": [{ "pkg": "linux", "dep_kinds": [{ "kind": null }] }] },
                { "id": "linux", "features": ["math", "video", "webview"], "deps": [
                    { "pkg": "gtk", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "gst", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "webkit", "dep_kinds": [{ "kind": null }] }
                ] },
                { "id": "gtk", "features": [], "deps": [] },
                { "id": "gst", "features": [], "deps": [] },
                { "id": "webkit", "features": [], "deps": [
                    { "pkg": "gtk", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "soup", "dep_kinds": [{ "kind": null }] }
                ] },
                { "id": "soup", "features": [], "deps": [] }
            ] }
        });
        let hack = super::hack_dependencies(
            &metadata,
            "app-describe",
            "app-hack",
            "x86_64-unknown-linux-gnu",
            &super::parse_tree_packages(
                "app-native v0.1.0\nnsh-platform-linux v0.5.0\ngtk4 v0.11.5\ngstreamer v0.24.0\n",
            ),
        );
        // The platform's other features and dependencies stay shared.
        assert!(
            hack.contains(
                "package = \"nsh-platform-linux\", path = \"/nsh/crates/nsh-platform-linux\", \
                 default-features = false, features = [\"math\", \"video\"] }"
            ),
            "{hack}"
        );
        assert!(hack.contains("package = \"gtk4\""), "{hack}");
        assert!(hack.contains("package = \"gstreamer\""), "{hack}");
        // WebKitGTK's crates are the host's alone.
        assert!(!hack.contains("webkit6"), "{hack}");
        assert!(!hack.contains("soup3"), "{hack}");
    }

    /// A dependency a host's feature turns on stays in the hack when
    /// another feature the platform has turns it on too.
    #[test]
    fn the_hack_keeps_what_another_feature_needs() {
        let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
        let metadata = serde_json::json!({
            "workspace_members": ["describe", "hack"],
            "packages": [
                { "id": "describe", "name": "app-describe", "version": "0.0.0", "source": null, "manifest_path": "/ws/describe/Cargo.toml" },
                { "id": "hack", "name": "app-hack", "version": "0.0.0", "source": null, "manifest_path": "/ws/hack/Cargo.toml" },
                {
                    "id": "linux", "name": "nsh-platform-linux", "version": "0.5.0", "source": null,
                    "manifest_path": "/nsh/crates/nsh-platform-linux/Cargo.toml",
                    "features": { "webview": ["dep:webkit6"], "pages": ["dep:webkit6"] },
                    "dependencies": [{ "name": "webkit6", "rename": null, "optional": true }]
                },
                { "id": "webkit", "name": "webkit6", "version": "0.6.1", "source": crates_io, "manifest_path": "/r/Cargo.toml" }
            ],
            "resolve": { "nodes": [
                { "id": "describe", "features": [], "deps": [{ "pkg": "linux", "dep_kinds": [{ "kind": null }] }] },
                { "id": "hack", "features": [], "deps": [] },
                { "id": "linux", "features": ["pages", "webview"], "deps": [
                    { "pkg": "webkit", "dep_kinds": [{ "kind": null }] }
                ] },
                { "id": "webkit", "features": [], "deps": [] }
            ] }
        });
        let hack = super::hack_dependencies(
            &metadata,
            "app-describe",
            "app-hack",
            "x86_64-unknown-linux-gnu",
            &super::parse_tree_packages("nsh-platform-linux v0.5.0\nwebkit6 v0.6.1\n"),
        );
        assert!(hack.contains("features = [\"pages\"] }"), "{hack}");
        assert!(hack.contains("package = \"webkit6\""), "{hack}");
    }

    /// A workspace whose describing program builds `nsh-core` and what it
    /// depends on; the test runner alone builds `wgpu`.
    fn hack_metadata() -> serde_json::Value {
        serde_json::json!({
            "workspace_members": ["describe", "hack", "test"],
            "packages": [
                { "id": "describe", "name": "app-describe", "version": "0.0.0", "source": null, "manifest_path": "/ws/describe/Cargo.toml" },
                { "id": "hack", "name": "app-hack", "version": "0.0.0", "source": null, "manifest_path": "/ws/hack/Cargo.toml" },
                { "id": "test", "name": "app-test", "version": "0.0.0", "source": null, "manifest_path": "/ws/test/Cargo.toml" },
                { "id": "core", "name": "nsh-core", "version": "0.5.0", "source": null, "manifest_path": "/nsh/crates/nsh-core/Cargo.toml" },
                { "id": "sv1", "name": "smallvec", "version": "1.15.1", "source": "registry+https://github.com/rust-lang/crates.io-index", "manifest_path": "/r/Cargo.toml" },
                { "id": "sv2", "name": "smallvec", "version": "2.0.0", "source": "sparse+https://index.crates.io/", "manifest_path": "/r/Cargo.toml" },
                { "id": "git", "name": "taffy", "version": "0.9.0", "source": "git+https://github.com/x/taffy?branch=main#abc", "manifest_path": "/g/Cargo.toml" },
                { "id": "cc", "name": "cc", "version": "1.2.0", "source": "registry+https://github.com/rust-lang/crates.io-index", "manifest_path": "/r/Cargo.toml" },
                { "id": "other", "name": "private", "version": "1.0.0", "source": "registry+https://example.com/index", "manifest_path": "/r/Cargo.toml" },
                { "id": "dev", "name": "pretty", "version": "1.0.0", "source": "registry+https://github.com/rust-lang/crates.io-index", "manifest_path": "/r/Cargo.toml" },
                { "id": "only-test", "name": "wgpu", "version": "27.0.0", "source": "registry+https://github.com/rust-lang/crates.io-index", "manifest_path": "/r/Cargo.toml" }
            ],
            "resolve": { "nodes": [
                { "id": "describe", "features": [], "deps": [
                    { "pkg": "core", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "hack", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "dev", "dep_kinds": [{ "kind": "dev" }] }
                ] },
                { "id": "hack", "features": [], "deps": [{ "pkg": "only-test", "dep_kinds": [{ "kind": null }] }] },
                { "id": "test", "features": [], "deps": [{ "pkg": "only-test", "dep_kinds": [{ "kind": null }] }] },
                { "id": "core", "features": ["declarations", "shader", "svg"], "deps": [
                    { "pkg": "sv1", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "sv2", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "git", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "other", "dep_kinds": [{ "kind": null }] },
                    { "pkg": "cc", "dep_kinds": [{ "kind": "build" }] }
                ] },
                { "id": "sv1", "features": ["const_generics"], "deps": [] },
                { "id": "sv2", "features": [], "deps": [] },
                { "id": "git", "features": ["default"], "deps": [] },
                { "id": "cc", "features": [], "deps": [] },
                { "id": "other", "features": [], "deps": [] },
                { "id": "dev", "features": [], "deps": [] },
                { "id": "only-test", "features": [], "deps": [] }
            ] }
        })
    }

    /// `cargo tree -p app-describe` of [`hack_metadata`].
    const DESCRIBE_TREE: &str = "app-describe v0.0.0 (/ws/describe)\n\
         nsh-core v0.5.0 (/nsh/crates/nsh-core)\n\
         smallvec v1.15.1\n\
         smallvec v2.0.0\n\
         taffy v0.9.0 (https://github.com/x/taffy?branch=main#abc)\n\
         private v1.0.0 (registry `example`)\n\
         cc v1.2.0\n\
         nsh-core v0.5.0 (/nsh/crates/nsh-core) (*)\n";

    fn hack_of(metadata: &serde_json::Value, tree: &str) -> String {
        super::hack_dependencies(
            metadata,
            "app-describe",
            "app-hack",
            "x86_64-unknown-linux-gnu",
            &super::parse_tree_packages(tree),
        )
    }

    #[test]
    fn the_hack_names_what_describe_builds_with_its_resolved_features() {
        let hack = hack_of(&hack_metadata(), DESCRIBE_TREE);
        let (normal, build) = hack
            .split_once("[target.\"x86_64-unknown-linux-gnu\".build-dependencies]")
            .unwrap();
        assert_eq!(
            normal.trim(),
            "[target.\"x86_64-unknown-linux-gnu\".dependencies]\n\
             nsh-core-0-5-0 = { package = \"nsh-core\", path = \"/nsh/crates/nsh-core\", default-features = false, features = [\"declarations\", \"shader\", \"svg\"] }\n\
             smallvec-1-15-1 = { package = \"smallvec\", version = \"1.15.1\", default-features = false, features = [\"const_generics\"] }\n\
             smallvec-2-0-0 = { package = \"smallvec\", version = \"2.0.0\", default-features = false, features = [] }\n\
             taffy-0-9-0 = { package = \"taffy\", git = \"https://github.com/x/taffy\", branch = \"main\", default-features = false, features = [\"default\"] }"
        );
        assert_eq!(
            build.trim(),
            "cc-1-2-0 = { package = \"cc\", version = \"1.2.0\", default-features = false, features = [] }"
        );
    }

    /// Another program's features add a package to the workspace's graph
    /// (`nsh-engine`'s `js` turning QuickJS on): the hack stays empty
    /// rather than make the describing program build it.
    #[test]
    fn the_hack_is_empty_when_the_workspace_adds_to_describes_packages() {
        let tree = DESCRIBE_TREE.replace("smallvec v2.0.0\n", "");
        assert_eq!(hack_of(&hack_metadata(), &tree), "");
    }

    /// `cargo tree` names packages by name and version: when two sources
    /// supply one of describe's, the hack stays empty.
    #[test]
    fn the_hack_is_empty_when_describes_packages_are_ambiguous() {
        let mut metadata = hack_metadata();
        metadata["packages"].as_array_mut().unwrap().push(serde_json::json!(
            { "id": "sv1-git", "name": "smallvec", "version": "1.15.1", "source": "git+https://example.com/smallvec#abc", "manifest_path": "/g/Cargo.toml" }
        ));
        assert_eq!(hack_of(&metadata, DESCRIBE_TREE), "");
    }

    #[test]
    fn a_tizen_workspace_takes_the_forks_and_defines_the_one_export() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-tizen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.nsh = Nsh::Registry;
        assert_eq!(app.tizen_workspace().unwrap(), app.workspace.join("tizen"));
        let read = |file: &str| std::fs::read_to_string(app.workspace.join(file)).unwrap();
        let version = super::VERSION;
        let mut patches = String::new();
        for crate_ in [
            "gpui-fast-scheduler",
            "gpui-fast-macros",
            "gpui-fast",
            "gpui-fast-apple",
            "gpui-fast-d3d11",
            "gpui-fast-wgpu",
            "gpui-fast-macos",
            "gpui-fast-linux",
            "gpui-fast-windows",
            "gpui-fast-web",
            "gpui-fast-platform",
        ] {
            patches.push_str(&format!(
                "{crate_} = {{ git = \"https://github.com/dXnSix/gpui-fast\", branch = \"tizen-release\" }}\n"
            ));
        }
        for crate_ in [
            "wgpu-hal",
            "naga",
            "naga-types",
            "wgpu-types",
            "wgpu-naga-bridge",
            "wgpu-core",
            "wgpu-core-deps-apple",
            "wgpu-core-deps-emscripten",
            "wgpu-core-deps-wasm",
            "wgpu-core-deps-windows-linux-android",
            "wgpu",
        ] {
            patches.push_str(&format!(
                "{crate_} = {{ git = \"https://github.com/dXnSix/wgpu\", branch = \"v30-tizen\" }}\n"
            ));
        }
        // As every generated workspace: what the app does not write is
        // optimized, its own crate is not.
        let mut debug =
            "\n[profile.dev.package.\"*\"]\nopt-level = 1\ndebug = \"line-tables-only\"\n"
                .to_owned();
        debug.extend(
            ["quickjs-jit-sys", "taffy", "objc2", "objc2-encode"]
                .iter()
                .map(|p| format!("\n[profile.dev.package.{p}]\nopt-level = 3\n")),
        );
        debug.push_str("\n[profile.dev.package.\"app-native\"]\nopt-level = 0\ndebug = true\n");
        assert_eq!(
            read("tizen/Cargo.toml"),
            format!(
                "# Generated by nsh for the app's Rust crate (nsh.json \"rust\"): do not edit.\n\
                 [workspace]\nresolver = \"3\"\nmembers = [\"tizen-lib\"]\n\n\
                 # As nsh's GPUI workspace builds the TV libraries: for size.\n\
                 [profile.release]\nopt-level = 3\nlto = \"fat\"\ncodegen-units = 1\n{debug}\n\
                 [patch.crates-io]\n{patches}"
            )
        );
        let name = app.bin("tizen-lib");
        let lib = name.replace('-', "_");
        assert_eq!(
            read("tizen/tizen-lib/Cargo.toml"),
            format!(
                "[package]\nname = {name:?}\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                 [lib]\nname = {lib:?}\npath = \"lib.rs\"\ncrate-type = [\"cdylib\"]\n\n\
                 [features]\ndev = [\"nsh-platform-tizen/dev\"]\n\n\
                 [dependencies]\nnsh-core = {{ version = \"={version}\" }}\n\
                 nsh-platform-tizen = {{ version = \"={version}\", default-features = false }}\n\
                 nsh-base = {{ version = \"={version}\", features = [\"highlight\"] }}\n{}\n",
                app.dependencies()
            )
        );
        // The library's one export is its own entry, which hands the
        // runtime the UI sets; the crate's entry (feature `entry`) stays out.
        let cfg = "#[cfg(target_vendor = \"tizen\")]\n";
        let entry = |run: &str| {
            format!(
                "// The library's entry is this one; nsh-platform-tizen's own (feature `entry`) stays out.\n\
                 {cfg}const _: () = assert!(\n    !nsh::ENTRY,\n    \
                 \"nsh-platform-tizen's feature `entry` defines nsh_tizen_main too: depend on it with default-features = false\"\n);\n\n\
                 /// The library's one export, the C# host's P/Invoke: the runtime with the app's UI sets.\n\
                 ///\n/// # Safety\n///\n\
                 /// Called by the host with `argc` NUL-terminated strings in `argv`, valid while the app runs.\n\
                 {cfg}#[unsafe(no_mangle)]\n\
                 pub unsafe extern \"C\" fn nsh_tizen_main(\n    \
                 argc: ::core::ffi::c_int,\n    argv: *mut *mut ::core::ffi::c_char,\n\
                 ) -> ::core::ffi::c_int {{\n    \
                 nsh::set_ui_sets(vec![nsh_base::registry(), set_app_app_native()]);\n    \
                 // SAFETY: argv as the host passes it, documented above.\n    \
                 unsafe {{ {run} }}\n}}\n"
            )
        };
        assert_eq!(
            read("tizen/tizen-lib/lib.rs"),
            format!(
                "//! The app's `libnsh.so` on Samsung TVs: the Tizen runtime with `nsh/base` and\n//! the app's Rust components.\n\n{}{}",
                entry("nsh::main(argc, argv)"),
                app.app_sets(cfg)
            )
        );
        let lib = read("tizen/tizen-lib/lib.rs");
        assert_eq!(lib.matches("#[unsafe(no_mangle)]").count(), 1, "{lib}");
        // Against a checkout: nsh's crates by path, in the same table.
        app.nsh = Nsh::Source(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
        app.tizen_workspace().unwrap();
        let manifest = read("tizen/Cargo.toml");
        assert_eq!(
            manifest.matches("[patch.crates-io]").count(),
            1,
            "{manifest}"
        );
        assert!(
            manifest.contains(&format!("[patch.crates-io]\n{patches}nsh-macros = ")),
            "{manifest}"
        );
        // Whatever this machine's separators (TOML escapes Windows' `\`).
        assert!(
            read("tizen/tizen-lib/Cargo.toml")
                .replace("\\\\", "/")
                .contains("crates/gpui/nsh-platform-tizen\", default-features = false }"),
            "{}",
            read("tizen/tizen-lib/Cargo.toml")
        );
        // A Rust app's root, which the library runs.
        app.root = Some(super::RootConfig {
            component: "App".into(),
            appearance: None,
            app_id: None,
            status_bar: None,
            url_schemes: Vec::new(),
            links: None,
            window: None,
            application: None,
            capabilities: None,
            translations: None,
            app_info: "{}".into(),
        });
        app.tizen_workspace().unwrap();
        let lib = read("tizen/tizen-lib/lib.rs");
        assert!(
            lib.contains(&entry("nsh::run_rust(argc, argv, app_root)")),
            "{lib}"
        );
        assert!(
            lib.contains(&format!("{cfg}fn app_root() -> nsh_core::element::Root {{")),
            "{lib}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `nsh-platform-tizen` is not on crates.io: an app's crates that take
    /// nsh from there are refused for Tizen before anything is written or
    /// built, saying how to build against a checkout.
    #[test]
    fn a_tizen_library_needs_a_checkout_of_nsh() {
        let dir =
            std::env::temp_dir().join(format!("nsh-rust-tizen-registry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.nsh = Nsh::Registry;
        let error = app
            .tizen(&dir.join("prebuilt"), false, &[crate::tizen::Arch::Armv7l])
            .unwrap_err()
            .to_string();
        assert!(error.contains("against a checkout of nsh"), "{error}");
        assert!(
            error.contains("nsh-platform-tizen is not on crates.io"),
            "{error}"
        );
        assert!(
            error.contains("nsh init --template rust --nsh-source <dir>"),
            "{error}"
        );
        assert!(!app.workspace.join("tizen").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_packaged_tsx_runner_uses_the_installed_nightly_commit() {
        let rev = "f577c51901a2857956f8ba0580da4db9ce3a3311";
        let nightly = Nsh::for_runner(None, "nightly", rev).unwrap();
        assert_eq!(
            nightly.dep("nsh-platform-macos", ", default-features = false"),
            format!(
                r#"{{ git = "https://github.com/longbridge/nsh", rev = "{rev}", default-features = false }}"#
            ),
        );
        assert_eq!(Nsh::for_runner(None, "stable", rev).unwrap(), Nsh::Registry);
        assert!(Nsh::for_runner(None, "nightly", "unknown").is_err());
        let local = PathBuf::from("checkout");
        assert_eq!(
            Nsh::for_runner(Some(local.clone()), "nightly", rev).unwrap(),
            Nsh::Source(local),
        );
    }

    /// nsh's own nshm links from where the hosts take nsh's crates, and the
    /// crates.io nsh crates other nshm ask for go there too: one `nsh-core`.
    #[test]
    fn nsh_extra_links_where_nshs_crates_come_from() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-own-nshm-{}", std::process::id()));
        let rev = "f577c51901a2857956f8ba0580da4db9ce3a3311";
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let extra = |nsh: &Nsh| {
            AppCrate::new("nsh-extra".into(), dir.join("installed/nsh-extra"))
                .with_features(vec!["speech".into()])
                .linked_with(nsh)
        };
        let cases = [
            (
                Nsh::Nightly(rev),
                format!(r#"git = "https://github.com/longbridge/nsh", rev = "{rev}""#),
            ),
            (Nsh::Registry, format!(r#"version = "={}""#, super::VERSION)),
            (
                Nsh::Source(checkout.clone()),
                format!(
                    "path = {:?}",
                    checkout.join("crates").join("nsh-extra").to_string_lossy()
                ),
            ),
        ];
        for (nsh, keys) in cases {
            let mut app = app(&dir, &[], None);
            app.nsh = nsh.clone();
            app.crates = vec![extra(&nsh)];
            // Another Rust nshm from crates.io, which asks for nsh-core there.
            app.modules = vec![(
                "acme-gauge".into(),
                "acme-gauge".into(),
                dir.join("installed/acme-gauge"),
            )];
            assert!(!app.crates[0].is_listed() && app.crates[0].is_fetched());
            app.write_workspace().unwrap();
            let line = format!(
                r#"app_nsh_extra = {{ package = "nsh-extra", {keys}, features = ["speech"] }}"#
            );
            let host =
                std::fs::read_to_string(app.workspace.join("macos-host/Cargo.toml")).unwrap();
            assert!(host.contains(&line), "{nsh:?}: {host}");
            let core = format!("nsh-core = {}", nsh.dep("nsh-core", ""));
            assert!(host.contains(&core), "{nsh:?}: {host}");
            let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
            assert_eq!(
                manifest.matches("[patch.crates-io]").count(),
                1,
                "{manifest}"
            );
            assert!(manifest.contains("acme-gauge = { path ="), "{manifest}");
            match nsh {
                Nsh::Registry => assert!(!manifest.contains("nsh-core ="), "{manifest}"),
                _ => {
                    assert!(manifest.contains(&core), "{nsh:?}: {manifest}");
                    let extra = format!("nsh-extra = {}", nsh.dep("nsh-extra", ""));
                    assert!(manifest.contains(&extra), "{nsh:?}: {manifest}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_crates_io_every_crate_of_nsh_is_this_version() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-registry-{}", std::process::id()));
        let mut app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.nsh = Nsh::Registry;
        app.write_workspace().unwrap();
        app.gpui_workspace().unwrap();
        let exact = format!("{{ version = \"={}\"", super::VERSION);
        for file in [
            "describe/Cargo.toml",
            "test/Cargo.toml",
            "macos-host/Cargo.toml",
            "ios-app/Cargo.toml",
            "android/Cargo.toml",
            "web/Cargo.toml",
            "gpui/gpui-host/Cargo.toml",
        ] {
            let manifest = std::fs::read_to_string(app.workspace.join(file)).unwrap();
            assert!(manifest.contains(&exact), "{file}: {manifest}");
            let by_path = manifest
                .lines()
                .any(|l| l.starts_with("nsh-") && l.contains("path ="));
            assert!(!by_path, "{file}: {manifest}");
        }
        for file in ["Cargo.toml", "gpui/Cargo.toml"] {
            let manifest = std::fs::read_to_string(app.workspace.join(file)).unwrap();
            assert!(
                !manifest.contains("[patch.crates-io]"),
                "{file}: {manifest}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_hosts_optimize_interaction_dependencies_in_debug() {
        let dir =
            std::env::temp_dir().join(format!("nsh-rust-debug-profile-{}", std::process::id()));
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        app.gpui_workspace().unwrap();
        for file in ["Cargo.toml", "gpui/Cargo.toml"] {
            let manifest = std::fs::read_to_string(app.workspace.join(file)).unwrap();
            assert!(
                manifest.contains(
                    "[profile.dev.package.\"*\"]\nopt-level = 1\ndebug = \"line-tables-only\""
                ),
                "{file} must tune third-party dev dependencies to opt-level = 1 with line tables: {manifest}"
            );
            for package in ["quickjs-jit-sys", "taffy", "objc2", "objc2-encode"] {
                assert!(
                    manifest.contains(&format!("[profile.dev.package.{package}]\nopt-level = 3")),
                    "{file} must keep {package} fast in debug builds"
                );
            }
            assert!(
                manifest
                    .contains("[profile.dev.package.\"app-native\"]\nopt-level = 0\ndebug = true"),
                "{file} must keep the app's own crate debuggable at opt-level = 0: {manifest}"
            );
            assert!(
                !manifest.contains("[profile.release"),
                "{file} must leave [profile.release] untouched: {manifest}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_profiles_tune_dev_and_design_while_leaving_release_and_web_untouched() {
        let dir =
            std::env::temp_dir().join(format!("nsh-rust-profiles-release-{}", std::process::id()));
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        assert!(
            manifest.contains(
                "[profile.dev.package.\"*\"]\nopt-level = 1\ndebug = \"line-tables-only\"\n"
            ),
            "{manifest}"
        );
        assert!(
            manifest.contains(
                "[profile.design]\ninherits = \"release\"\nopt-level = 1\ndebug = false\nlto = \"off\"\ncodegen-units = 16\nincremental = true\n"
            ),
            "{manifest}"
        );
        for package in ["quickjs-jit-sys", "taffy", "objc2", "objc2-encode"] {
            assert!(
                manifest.contains(&format!("[profile.dev.package.{package}]\nopt-level = 3\n")),
                "{manifest}"
            );
            assert!(
                manifest.contains(&format!(
                    "[profile.design.package.{package}]\nopt-level = 3\n"
                )),
                "{manifest}"
            );
        }
        assert!(
            manifest
                .contains("[profile.dev.package.\"app-native\"]\nopt-level = 0\ndebug = true\n"),
            "{manifest}"
        );
        // Production release and web profiles remain completely unaffected.
        assert!(!manifest.contains("[profile.release"), "{manifest}");
        assert!(
            manifest.contains(
                "[profile.web]\ninherits = \"release\"\nopt-level = \"z\"\nlto = \"fat\"\ncodegen-units = 1\nstrip = true\npanic = \"abort\"\n"
            ),
            "{manifest}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builds_go_to_cargo_target_dir_else_the_app_s_target() {
        let ws = Path::new("/apps/charts/.nsh/rust");
        let app = super::target_dir(ws, None).unwrap();
        assert_eq!(app, Path::new("/apps/charts/target"));
        assert_eq!(super::target_dir(ws, Some("".into())).unwrap(), app);
        // Absolute on this system: `/cache/target` has no drive on Windows.
        let absolute = if cfg!(windows) {
            r"C:\cache\target"
        } else {
            "/cache/target"
        };
        let shared = super::target_dir(ws, Some(absolute.into())).unwrap();
        assert_eq!(shared, Path::new(absolute));
        let relative = super::target_dir(ws, Some("build".into())).unwrap();
        assert_eq!(relative, std::env::current_dir().unwrap().join("build"));
    }

    #[test]
    fn the_app_s_crates_say_where_nsh_comes_from() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-versions-{}", std::process::id()));
        let checkout =
            dunce::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
        let by_path = |c: &str| {
            let path = checkout.join("crates").join(c);
            format!("{c} = {{ path = {:?} }}\n", path.to_string_lossy())
        };
        let of = |crates: &[(&str, String)]| {
            let crates: Vec<AppCrate> = crates
                .iter()
                .map(|(package, deps)| {
                    let crate_dir = dir.join(package);
                    write_crate(&crate_dir, package, "", deps);
                    AppCrate::new((*package).into(), crate_dir)
                })
                .collect();
            Nsh::of(&crates).map_err(|e| e.to_string())
        };
        let this = super::VERSION;
        // crates.io: this version, exactly or by a requirement it meets.
        let exact = format!("nsh-core = \"={this}\"\n");
        assert_eq!(of(&[("a", exact.clone())]), Ok(Nsh::Registry));
        let caret = format!("nsh-core = \"{this}\"\nserde = \"1\"\n");
        assert_eq!(of(&[("a", caret)]), Ok(Nsh::Registry));
        // Another version: still crates.io, retargeted to this one.
        let other = of(&[("a", "nsh-base = \"=0.0.1\"\n".into())]);
        assert_eq!(other, Ok(Nsh::Registry));
        // By path: the checkout the crates are in, GPUI's a level deeper.
        let source = Ok(Nsh::Source(checkout.clone()));
        assert_eq!(of(&[("a", by_path("nsh-core"))]), source);
        let gpui = by_path("gpui/nsh-platform-gpui")
            .replace("gpui/nsh-platform-gpui =", "nsh-platform-gpui =");
        assert_eq!(
            of(&[("a", format!("{}{gpui}", by_path("nsh-base")))]),
            source
        );
        // One place only.
        let error = of(&[("a", by_path("nsh-core")), ("b", exact)]).unwrap_err();
        assert!(error.contains("from one place"), "{error}");
        // No nsh at all: crates.io (the build then asks for the entry).
        write_crate(&dir.join("plain"), "plain", "", "");
        let plain = format!("plain = {{ path = {:?} }}\n", dir.join("plain"));
        assert_eq!(of(&[("a", plain)]), Ok(Nsh::Registry));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crates_that_take_nsh_through_another_crate_use_its_nsh() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-through-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // A checkout of nsh's own (its crates need nothing to resolve) and a
        // framework that depends on it, as an app's crates would.
        let checkout = dir.join("nsh");
        write_crate(&checkout.join("crates/nsh-core"), "nsh-core", "", "");
        let core = checkout.join("crates/nsh-core");
        let checkout = dunce::canonicalize(&checkout).unwrap();
        write_crate(
            &dir.join("framework"),
            "framework",
            "",
            &format!("nsh-core = {{ path = {core:?} }}\n"),
        );
        let framework = format!("framework = {{ path = {:?} }}\n", dir.join("framework"));
        let of = |crates: &[(&str, String)]| {
            let crates: Vec<AppCrate> = crates
                .iter()
                .map(|(package, deps)| {
                    let crate_dir = dir.join(package);
                    write_crate(&crate_dir, package, "", deps);
                    AppCrate::new((*package).into(), crate_dir)
                })
                .collect();
            Nsh::of(&crates).map_err(|e| e.to_string())
        };
        let source = Ok(Nsh::Source(checkout.clone()));
        // Only through the framework: its checkout.
        assert_eq!(of(&[("a", framework.clone())]), source);
        // Next to a crate that names the same checkout itself.
        let direct = format!("nsh-core = {{ path = {core:?} }}\n");
        assert_eq!(
            of(&[("a", framework.clone()), ("b", direct.clone())]),
            source
        );
        // A development dependency is not what the crate builds with.
        let dev = format!("[dev-dependencies]\n{framework}");
        assert_eq!(of(&[("a", dev)]), Ok(Nsh::Registry));
        // Another place than a crate that names nsh: stopped, saying how.
        let other = format!("nsh-core = \"={}\"\n", super::VERSION);
        let error = of(&[("a", framework), ("b", other)]).unwrap_err();
        assert!(error.contains("through framework"), "{error}");
        assert!(error.contains("from one place"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dev_dependency_on_nsh_does_not_choose_the_generated_workspace_s_nsh() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"dev-app\"\nversion = \"0.1.0\"\n\n[dev-dependencies]\nnsh-testing = { git = \"https://example.com/nsh.git\", rev = \"0123456789abcdef0123456789abcdef01234567\" }\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        let nsh = Nsh::resolve(&[AppCrate::new("dev-app".into(), dir.clone())]).unwrap();
        assert_eq!(nsh, Nsh::Registry);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retargeted_manifest_asks_for_this_version_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("nsh-retarget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = dir.join("app");
        write_crate(
            &app,
            "app-native",
            "",
            "nsh-core = \"=0.0.1\"\nnsh-base = { git = \"https://example.com/nsh.git\", tag = \"v0.0.1\", default-features = false }\nserde = { version = \"1\", features = [\"rc\"] }\n",
        );
        let crates = [AppCrate::new("app-native".into(), app.clone())];
        assert!(super::retargeted(&crates, &Nsh::Registry).unwrap());
        let out = super::write_retargeted(&dir.join("ws"), &app, &Nsh::Registry).unwrap();
        let text = std::fs::read_to_string(out.join("Cargo.toml")).unwrap();
        let this = super::VERSION;
        assert!(
            text.contains(&format!("\"nsh-core\" = {{ version = \"={this}\"")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "\"nsh-base\" = {{ version = \"={this}\", default-features = false"
            )),
            "{text}"
        );
        assert!(text.contains("features = [\"rc\"]"), "{text}");
        assert!(!text.contains("example.com"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two installed nshm built for another nsh, one depending on the
    /// other by version (nsh-icon-lucide on nsh-icon): both are retargeted,
    /// and the workspace patches the depended-on one to its retargeted
    /// manifest, the one the hosts link, so Cargo sees one package of that
    /// name, not that and the installed copy.
    #[test]
    fn an_nshm_depending_on_a_retargeted_nshm_links_one_copy() {
        let dir = std::env::temp_dir().join(format!("nsh-retarget-nshm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let icon = dir.join("installed/acme-icon");
        let set = dir.join("installed/acme-icon-set");
        write_crate(&icon, "acme-icon", "", "nsh-core = \"=0.0.1\"\n");
        write_crate(
            &set,
            "acme-icon-set",
            "",
            "nsh-core = \"=0.0.1\"\nacme-icon = \"0.1.0\"\n",
        );
        let mut app = app(
            &dir,
            &[("acme-icon", icon.clone()), ("acme-icon-set", set.clone())],
            None,
        );
        app.nsh = Nsh::Registry;
        app.retargeted = super::retargeted(&app.crates, &app.nsh).unwrap();
        assert!(app.retargeted);
        app.modules = vec![
            ("acme-icon".into(), "acme-icon".into(), icon.clone()),
            ("acme-icon-set".into(), "acme-icon-set".into(), set.clone()),
        ];
        app.write_workspace().unwrap();
        let retargeted = |package: &str| {
            app.workspace
                .join("app-crates")
                .join(package)
                .to_string_lossy()
                .into_owned()
        };
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        for package in ["acme-icon", "acme-icon-set"] {
            let patch = format!("{package} = {{ path = {:?} }}", retargeted(package));
            assert!(manifest.contains(&patch), "{manifest}");
        }
        assert!(!manifest.contains(&*icon.to_string_lossy()), "{manifest}");
        let host = std::fs::read_to_string(app.workspace.join("macos-host/Cargo.toml")).unwrap();
        assert!(
            host.contains(&format!(
                "app_acme_icon = {{ package = \"acme-icon\", path = {:?}",
                retargeted("acme-icon")
            )),
            "{host}"
        );
        // The dependent's retargeted manifest still asks for it by version:
        // the patch above is what sends it to the same copy.
        let set_manifest =
            std::fs::read_to_string(app.workspace.join("app-crates/acme-icon-set/Cargo.toml"))
                .unwrap();
        assert!(
            set_manifest.contains("version = \"^0.1.0\""),
            "{set_manifest}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An nshm asking for another version of nsh than the checkout or the
    /// nightly the workspace builds against is retargeted too: the
    /// `[patch.crates-io]` to them only replaces a requirement their
    /// version meets, else Cargo builds a second `nsh-core` from crates.io.
    #[test]
    fn another_version_is_retargeted_to_a_checkout_or_a_nightly() {
        let dir = std::env::temp_dir().join(format!("nsh-retarget-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let checkout =
            dunce::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
        let version = super::checkout_version(&checkout).unwrap();
        let source = Nsh::Source(checkout.clone());
        let nightly = Nsh::Nightly("0123456789abcdef0123456789abcdef01234567");
        let nshm = dir.join("nshm");
        write_crate(&nshm, "old-nshm", "", "nsh-core = \"^0.0.1\"\n");
        let current = dir.join("current");
        write_crate(
            &current,
            "current-nshm",
            "",
            &format!("nsh-core = \"{version}\"\n"),
        );
        let old = [AppCrate::new("old-nshm".into(), nshm.clone())];
        let new = [AppCrate::new("current-nshm".into(), current)];
        assert!(super::retargeted(&old, &source).unwrap());
        assert!(super::retargeted(&old, &nightly).unwrap());
        assert!(!super::retargeted(&new, &source).unwrap());
        assert!(!super::retargeted(&new, &nightly).unwrap());
        let out = super::write_retargeted(&dir.join("ws"), &nshm, &source).unwrap();
        let text = std::fs::read_to_string(out.join("Cargo.toml")).unwrap();
        let core = checkout.join("crates").join("nsh-core");
        assert!(
            text.contains(&format!(
                "\"nsh-core\" = {{ path = {:?}",
                core.to_string_lossy()
            )),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// nsh's own nshm installed from nsh's repository (`nsh-extra` from a
    /// nightly) is only its crate and the workspace's manifest: Cargo
    /// cannot read it alone, and it is never retargeted (longbridge/nsh#4142).
    #[test]
    fn nshs_own_nshm_copy_is_not_read_for_retargeting() {
        let dir =
            std::env::temp_dir().join(format!("nsh-rust-own-nshm-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let krate = dir.join("crates/nsh-extra");
        std::fs::create_dir_all(krate.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.8.0\"\n\n[workspace.dependencies]\nnsh-core = { version = \"0.8.0\", path = \"crates/nsh-core\" }\n",
        )
        .unwrap();
        std::fs::write(
            krate.join("Cargo.toml"),
            "[package]\nname = \"nsh-extra\"\nversion.workspace = true\nedition = \"2021\"\n\n[dependencies]\nnsh-core.workspace = true\n",
        )
        .unwrap();
        std::fs::write(krate.join("src/lib.rs"), "").unwrap();
        let extra = AppCrate::new("nsh-extra".into(), krate.clone());
        assert!(super::package_metadata(&krate).is_err());
        assert!(!super::retargeted(&[extra], &Nsh::Registry).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unresolved_git_pin_is_not_retargeted_by_itself() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-optional-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_crate(
            &dir,
            "optional-app",
            "",
            "nsh-core = { git = \"https://example.com/nsh.git\", rev = \"0123456789abcdef0123456789abcdef01234567\", optional = true }\nserde = \"1\"\n",
        );
        let crates = [AppCrate::new("optional-app".into(), dir.clone())];
        assert!(!super::retargeted(&crates, &Nsh::Registry).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_resolution_uses_patched_registry_dependencies_and_renamed_edges() {
        let mut dependencies = vec![serde_json::json!({
            "name": "nsh-core", "rename": "core_runtime", "req": "=0.1.1",
            "source": "registry+https://github.com/rust-lang/crates.io-index"
        })];
        let metadata = serde_json::json!({
            "packages": [
                {"name": "app-native", "id": "app"},
                {"name": "nsh-core", "id": "core",
                 "source": "git+https://example.com/nsh.git?branch=main#0123456789abcdef0123456789abcdef01234567",
                 "manifest_path": "/cargo/git/checkouts/nsh/locked/crates/nsh-core/Cargo.toml"}
            ],
            "resolve": {"nodes": [
                {"id": "app", "deps": [{"name": "core_runtime", "pkg": "core"}]}
            ]}
        });
        super::resolve_git_dependencies(&mut dependencies, &metadata, "app-native").unwrap();
        assert_eq!(dependencies[0]["git"], "https://example.com/nsh.git");
        assert_eq!(
            dependencies[0]["rev"],
            "0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(
            dependencies[0]["path"],
            "/cargo/git/checkouts/nsh/locked/crates/nsh-core"
        );
    }

    /// A Git dependency whose library is named apart from its package
    /// (`nsh-platform-android`'s is `nsh`) is found by its package, not
    /// taken for one from crates.io beside the others from Git.
    #[test]
    fn git_resolution_finds_dependencies_by_package_not_library_name() {
        let git = |name: &str| {
            serde_json::json!({
                "name": name, "req": "*",
                "source": "git+https://example.com/nsh.git?branch=main"
            })
        };
        let mut dependencies = vec![git("nsh-core"), git("nsh-platform-android")];
        let locked = "0123456789abcdef0123456789abcdef01234567";
        let resolved = |name: &str| {
            serde_json::json!({
                "name": name, "id": name,
                "source": format!("git+https://example.com/nsh.git?branch=main#{locked}"),
                "manifest_path": format!("/cargo/git/checkouts/nsh/locked/crates/{name}/Cargo.toml")
            })
        };
        let metadata = serde_json::json!({
            "packages": [
                {"name": "app-native", "id": "app"},
                resolved("nsh-core"),
                resolved("nsh-platform-android"),
                // Another package whose library is `nsh`.
                {"name": "other-nsh", "id": "other", "manifest_path": "/elsewhere/Cargo.toml"}
            ],
            "resolve": {"nodes": [
                {"id": "app", "deps": [
                    {"name": "nsh", "pkg": "other"},
                    {"name": "nsh_core", "pkg": "nsh-core"},
                    {"name": "nsh", "pkg": "nsh-platform-android"}
                ]}
            ]}
        });
        super::resolve_git_dependencies(&mut dependencies, &metadata, "app-native").unwrap();
        for (dep, name) in dependencies
            .iter()
            .zip(["nsh-core", "nsh-platform-android"])
        {
            assert_eq!(dep["git"], "https://example.com/nsh.git", "{name}");
            assert_eq!(dep["rev"], locked, "{name}");
            assert_eq!(
                dep["path"],
                format!("/cargo/git/checkouts/nsh/locked/crates/{name}"),
                "{name}"
            );
        }
    }

    #[test]
    fn git_dependencies_use_the_locked_checkout_and_patch_both_sources() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        write_crate(&repo.join("crates/nsh-core"), "nsh-core", "", "");
        write_crate(&repo.join("crates/nsh-base"), "nsh-base", "", "");
        std::fs::write(repo.join("Cargo.toml"), format!(
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n[workspace.package]\nversion = {:?}\n", super::VERSION
        )).unwrap();
        for args in [
            vec!["init"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=NSH test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "fixture",
            ],
        ] {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let repo_path = dunce::canonicalize(&repo).unwrap();
        let url = format!(
            "{}{}",
            if cfg!(windows) { "file:///" } else { "file://" },
            repo_path.to_string_lossy().replace('\\', "/")
        );
        let native = dir.join("app/native");
        write_crate(
            &native,
            "git-app",
            "",
            &format!("nsh-core = {{ git = {url:?} }}\nnsh-base = {{ git = {url:?} }}\n"),
        );
        let app_crate = AppCrate::new("git-app".into(), native.clone());
        let nsh = Nsh::resolve(std::slice::from_ref(&app_crate)).unwrap();
        let Nsh::Git {
            checkout,
            url: resolved_url,
            rev: resolved_rev,
        } = &nsh
        else {
            panic!("Git dependencies must keep their resolved source: {nsh:?}");
        };
        assert_eq!(resolved_url, &url);
        assert_ne!(checkout, &repo);
        assert!(checkout.join("crates/nsh-core/Cargo.toml").is_file());
        let resolved_rev = resolved_rev
            .as_deref()
            .expect("Cargo locks the Git dependency's revision");
        assert_eq!(super::checkout_rev(checkout).as_deref(), Some(resolved_rev));
        // The production entry point refuses a checkout of another revision,
        // naming both, and accepts the revision this nsh was built from.
        let built = "0".repeat(40);
        let error = Nsh::of_with(std::slice::from_ref(&app_crate), &built).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(resolved_rev), "{message}");
        assert!(message.contains(&built), "{message}");
        assert!(matches!(
            Nsh::of_with(std::slice::from_ref(&app_crate), resolved_rev),
            Ok(Nsh::Git { .. })
        ));
        // The same through a framework on that Git repository.
        let framework = dir.join("framework");
        write_crate(
            &framework,
            "framework",
            "",
            &format!("nsh-core = {{ git = {url:?} }}\n"),
        );
        let through = dir.join("app/through");
        write_crate(
            &through,
            "through-app",
            "",
            &format!("framework = {{ path = {framework:?} }}\n"),
        );
        let through = Nsh::resolve(&[AppCrate::new("through-app".into(), through)]).unwrap();
        assert_eq!(through, nsh, "a framework's Git nsh is the app's");
        let mut app = app(&dir.join("app"), &[("git-app", native)], None);
        app.nsh = nsh;
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        assert!(manifest.contains("[patch.crates-io]"), "{manifest}");
        assert!(manifest.contains(&format!("[patch.{url:?}]")), "{manifest}");
        // An immutable Cargo Git checkout keeps `[profile.dev.package."*"]`
        // (`opt-level = 3`) for `nsh-*` crates; only the app's own crates stay
        // unoptimized.
        assert!(
            manifest.contains("[profile.dev.package.\"git-app\"]\nopt-level = 0"),
            "{manifest}"
        );
        assert!(
            !manifest.contains("[profile.dev.package.\"nsh-platform-macos\"]"),
            "{manifest}"
        );
        // A local editable checkout (`Nsh::Source`) still overrides `nsh-*` to
        // `opt-level = 0` for fast incremental rebuilds.
        let source_dir = app.nsh.source().expect("checkout path").to_path_buf();
        app.nsh = Nsh::Source(source_dir);
        app.write_workspace().unwrap();
        let source_manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        assert!(
            source_manifest.contains("[profile.dev.package.\"nsh-platform-macos\"]\nopt-level = 0"),
            "{source_manifest}"
        );
        let host = std::fs::read_to_string(app.workspace.join("ios-host/Cargo.toml")).unwrap();
        assert!(host.contains("nsh-ios-host = { path ="), "{host}");
        assert!(!host.contains("version = \"="), "{host}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_git_pin_is_checked_by_version_when_a_revision_is_unknown() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-git-version-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace.package]\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        let rev = "1".repeat(40);
        // This nsh does not know its own revision: the checkout's version
        // is all that can be compared.
        let error = super::check_checkout(&dir, Some(&rev), "unknown").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("0.0.0"), "{message}");
        assert!(message.contains(super::VERSION), "{message}");
        // Nor can Git read the checkout (this directory is no repository):
        // the same version comparison applies.
        let error = super::check_checkout(&dir, None, &rev).unwrap_err();
        assert!(error.to_string().contains("0.0.0"), "{error}");
        std::fs::write(
            dir.join("Cargo.toml"),
            format!("[workspace.package]\nversion = \"{}\"\n", super::VERSION),
        )
        .unwrap();
        assert!(super::check_checkout(&dir, Some(&rev), "unknown").is_ok());
        assert!(super::check_checkout(&dir, None, &rev).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_dev_profile_builds_the_development_runtime_incrementally() {
        use crate::runtime::WebKind;
        let dir = std::env::temp_dir().join(format!("nsh-rust-web-dev-{}", std::process::id()));
        let app = app(
            &dir,
            &[
                ("app-charts", dir.join("charts")),
                ("app-storage", dir.join("storage")),
            ],
            None,
        );
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        assert_eq!(super::web_profile(WebKind::Dev), "web-dev");
        let profile = |name: &str| -> Vec<String> {
            let header = format!("[{name}]");
            let mut lines = manifest.lines().skip_while(|l| *l != header).skip(1);
            let mut keys = Vec::new();
            for line in lines.by_ref() {
                if line.starts_with('[') || line.is_empty() {
                    break;
                }
                keys.push(line.to_owned());
            }
            keys
        };
        let web_dev = profile("profile.web-dev");
        for key in [
            "inherits = \"dev\"",
            "opt-level = 1",
            "panic = \"abort\"",
            "debug-assertions = false",
        ] {
            assert!(web_dev.iter().any(|l| l == key), "{key}: {manifest}");
        }
        // Incremental: no LTO, and dev's codegen units.
        assert!(
            !web_dev
                .iter()
                .any(|l| l.starts_with("lto") || l.starts_with("codegen-units"))
        );
        assert_eq!(
            profile("profile.web-dev.package.\"*\""),
            ["opt-level = \"s\""]
        );
        assert!(profile("profile.web-dev.package.quickjs-jit-sys").is_empty());
        for package in ["app-charts", "app-storage"] {
            let name = format!("profile.web-dev.package.\"{package}\"");
            assert_eq!(profile(&name), ["opt-level = 1"], "{manifest}");
        }
        // As nsh's own manifest, for the debug builds of the hosts: each
        // table once, or Cargo rejects the manifest as a duplicate key.
        assert_eq!(
            profile("profile.dev.package.quickjs-jit-sys"),
            ["opt-level = 3"]
        );
        assert_eq!(profile("profile.dev.package.taffy"), ["opt-level = 3"]);
        for table in [
            "[profile.dev.package.quickjs-jit-sys]",
            "[profile.dev.package.taffy]",
            "[profile.web-dev]",
        ] {
            assert_eq!(manifest.matches(table).count(), 1, "{table}: {manifest}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A design tool's optimized runs ([`super::DESIGN_HOST`]): the
    /// describing program with the desktops' development hosts in the
    /// generated `design` profile; release runners, the other hosts and the
    /// other runs as before.
    mod design_builds {
        use std::ffi::OsStr;

        use super::super::{Profile, design_mode_host, host_profile, is_design_release_run};
        use crate::runtime::Platform;

        const DESKTOPS: [Platform; 3] = [Platform::MacOs, Platform::Linux, Platform::Windows];
        const OTHERS: [Platform; 5] = [
            Platform::IphoneOs,
            Platform::IphoneSimulator,
            Platform::MacCatalyst,
            Platform::Gpui,
            Platform::Tui,
        ];

        #[test]
        fn only_a_release_run_on_a_desktop_with_a_design_socket_is_one() {
            let socket = Some(OsStr::new("tcp:127.0.0.1:9"));
            for platform in DESKTOPS {
                assert!(is_design_release_run(true, platform, socket));
                assert!(!is_design_release_run(false, platform, socket));
                assert!(!is_design_release_run(true, platform, None));
                assert!(!is_design_release_run(true, platform, Some(OsStr::new(""))));
            }
            for platform in OTHERS {
                assert!(
                    !is_design_release_run(true, platform, socket),
                    "{platform:?}"
                );
            }
        }

        #[test]
        fn the_desktops_hosts_build_with_the_design_profile() {
            for platform in DESKTOPS {
                assert!(design_mode_host(platform).is_some_and(|h| h.ends_with("-host")));
                assert_eq!(
                    host_profile(platform, false, true, true),
                    Profile::Design,
                    "{platform:?}"
                );
            }
            assert_eq!(design_mode_host(Platform::MacOs), Some("macos-host"));
            assert_eq!(Profile::Design.custom(), Some("design"));
        }

        #[test]
        fn release_runners_keep_their_own_profile() {
            for platform in DESKTOPS.into_iter().chain([Platform::IphoneOs]) {
                for design in [false, true] {
                    assert_eq!(
                        host_profile(platform, true, true, design),
                        Profile::Runner,
                        "{platform:?}"
                    );
                }
            }
            assert_eq!(Profile::Runner.custom(), Some(super::super::RUNNER_PROFILE));
            assert_eq!(Profile::Release.custom(), None);
        }

        #[test]
        fn other_runs_build_as_before() {
            for platform in DESKTOPS {
                assert_eq!(host_profile(platform, false, true, false), Profile::Release);
                assert_eq!(host_profile(platform, false, false, false), Profile::Dev);
            }
            // GPUI's and the terminal's workspaces have no design mode and
            // define no `design` profile: an optimized host stays `release`.
            for platform in OTHERS {
                assert_eq!(design_mode_host(platform), None, "{platform:?}");
                assert_eq!(host_profile(platform, false, true, true), Profile::Release);
            }
        }

        #[test]
        fn the_workspace_defines_the_design_profile_once_and_leaves_release_alone() {
            let dir = std::env::temp_dir().join(format!("nsh-rust-design-{}", std::process::id()));
            let app = super::app(&dir, &[("app-native", dir.join("native"))], None);
            app.write_workspace().unwrap();
            let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
            let design: Vec<&str> = manifest
                .lines()
                .skip_while(|l| *l != "[profile.design]")
                .skip(1)
                .take_while(|l| !l.is_empty() && !l.starts_with('['))
                .collect();
            assert_eq!(
                design,
                [
                    "inherits = \"release\"",
                    "opt-level = 1",
                    "debug = false",
                    "lto = \"off\"",
                    "codegen-units = 16",
                    "incremental = true",
                ],
                "{manifest}"
            );
            assert_eq!(
                manifest.matches("[profile.design]").count(),
                1,
                "{manifest}"
            );
            for package in ["quickjs-jit-sys", "taffy", "objc2", "objc2-encode"] {
                let header = format!("[profile.design.package.{package}]");
                assert_eq!(manifest.matches(&header).count(), 1, "{manifest}");
                assert!(
                    manifest.contains(&format!("{header}\nopt-level = 3")),
                    "{manifest}"
                );
            }
            assert!(
                manifest.contains(
                    "[profile.dev.package.\"*\"]\nopt-level = 1\ndebug = \"line-tables-only\""
                ),
                "{manifest}"
            );
            // What packages build with is Cargo's `release`, as before.
            assert!(!manifest.contains("[profile.release"), "{manifest}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_describing_program_built_alone_skips_optimization_and_debug_info() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-describe-{}", std::process::id()));
        let mut app = app(&dir, &[("app-charts", dir.join("charts"))], None);
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        let profile = |name: &str| -> Vec<String> {
            let header = format!("[{name}]");
            manifest
                .lines()
                .skip_while(|l| *l != header)
                .skip(1)
                .take_while(|l| !l.starts_with('[') && !l.is_empty())
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(
            profile(&format!("profile.{}", super::DESCRIBE_PROFILE)),
            [
                "inherits = \"release\"",
                "opt-level = 0",
                "debug = false",
                "strip = \"none\"",
                "debug-assertions = true",
                "overflow-checks = true",
                "lto = false",
                "codegen-units = 256",
                "incremental = false",
            ],
            "{manifest}"
        );
        // It inherits `release` because nothing here names a package for
        // it: `dev`'s package tables (optimized dependencies, the app's
        // crates with full debug info) would carry over to a profile
        // inheriting `dev`.
        assert!(!manifest.contains("[profile.release."), "{manifest}");
        assert!(
            !manifest.contains(&format!("[profile.{}.", super::DESCRIBE_PROFILE)),
            "{manifest}"
        );
        // Only a command that builds nothing else for this machine uses it.
        assert_eq!(app.describe_profile(), None);
        app.unify = false;
        assert_eq!(app.describe_profile(), Some(super::DESCRIBE_PROFILE));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_published_web_runtime_leaves_the_development_one_and_its_glue() {
        use crate::runtime::WebKind;
        let out = std::env::temp_dir().join(format!("nsh-rust-web-kinds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        for rust in [false, true] {
            let stem = |kind| {
                super::web_runtime_file(kind, rust)
                    .strip_suffix(".wasm")
                    .unwrap()
            };
            let (dev, browser) = (stem(WebKind::Dev), stem(WebKind::Browser));
            assert_ne!(dev, browser);
            // What `bindgen::install` leaves for the development runtime
            // when its crates call JS through wasm-bindgen.
            let dev_files = [
                out.join(format!("{dev}.wasm")),
                out.join(format!("{dev}-bindgen.js")),
                out.join(format!("{dev}-bindgen/snippets/a.js")),
            ];
            for file in &dev_files {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "dev").unwrap();
            }
            let built = out.join("built.wasm");
            std::fs::write(&built, "linkable").unwrap();
            crate::bindgen::install_linkable(&built, &out, browser).unwrap();
            for file in &dev_files {
                assert_eq!(
                    std::fs::read_to_string(file).unwrap(),
                    "dev",
                    "{}",
                    file.display()
                );
            }
            let published = out.join(format!("{browser}.wasm"));
            assert_eq!(std::fs::read_to_string(published).unwrap(), "linkable");
        }
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn web_dev_profile_leaves_the_release_runtime_s_profile_as_it_was() {
        use crate::runtime::WebKind;
        let dir = std::env::temp_dir().join(format!("nsh-rust-web-rel-{}", std::process::id()));
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        assert_eq!(super::web_profile(WebKind::Browser), "web");
        let web = "[profile.web]
inherits = \"release\"
opt-level = \"z\"
lto = \"fat\"
codegen-units = 1
strip = true
panic = \"abort\"
";
        assert!(manifest.contains(web), "{manifest}");
        // Its build scripts and proc-macros keep their symbols.
        assert!(
            manifest.contains("[profile.web.build-override]\nstrip = \"none\"\n"),
            "{manifest}"
        );
        assert_eq!(
            manifest.matches("[profile.web.package.").count(),
            0,
            "{manifest}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_runners_build_with_fat_lto_and_no_symbols_in_a_profile_of_their_own() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-runner-prof-{}", std::process::id()));
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        let manifest = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        let runner = format!(
            "[profile.{p}]\ninherits = \"release\"\nlto = \"fat\"\ncodegen-units = 1\nstrip = true\n\n[profile.{p}.build-override]\nstrip = \"none\"\n",
            p = super::RUNNER_PROFILE
        );
        assert!(manifest.contains(&runner), "{manifest}");
        // `nsh run --release`'s host keeps `release` as Cargo has it.
        assert!(!manifest.contains("[profile.release]"), "{manifest}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn a_development_session_links_the_android_library_without_the_runner_profile() {
        // `nsh run --target android`: rebuilt on every Rust change.
        assert_eq!(super::android_lib_profile(false, true), None);
        assert_eq!(super::android_lib_profile(true, true), None);
        // `nsh package`: the release runner, fat LTO over one codegen unit.
        assert_eq!(
            super::android_lib_profile(false, false),
            Some(super::RUNNER_PROFILE)
        );
        // A development host's library (`nsh test`, a TSX app's dev session).
        assert_eq!(super::android_lib_profile(true, false), None);
    }

    #[test]
    fn a_development_session_writes_the_android_runtime_where_packaging_will_not() {
        assert_eq!(
            super::android_runtime_dir(true, false, true),
            "android-rust-run"
        );
        assert_eq!(
            super::android_runtime_dir(true, false, false),
            "android-rust-release"
        );
        assert_eq!(
            super::android_runtime_dir(true, true, true),
            "android-rust-dev"
        );
        assert_eq!(super::android_runtime_dir(false, true, true), "android-dev");
        assert_eq!(
            super::android_runtime_dir(false, false, false),
            "android-release"
        );
    }
    #[test]
    fn writing_the_workspace_again_keeps_the_release_runners_main() {
        // `nsh package` writes a release runner's `main.rs` with the parts of
        // `nsh/base` it chose: the workspace written again on the next run,
        // before that choice, keeps it, so Cargo does not relink (#5362).
        let dir = std::env::temp_dir().join(format!("nsh-rust-app-runner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        let runner = app.workspace.join("macos-app/main.rs");
        let host = app.workspace.join("macos-host/main.rs");
        assert!(
            std::fs::read_to_string(&runner)
                .unwrap()
                .contains("set_ui_sets")
        );
        std::fs::write(&runner, "// chosen parts\n").unwrap();
        let before = std::fs::metadata(&runner).unwrap().modified().unwrap();
        std::fs::write(&host, "// stale\n").unwrap();
        app.write_workspace().unwrap();
        assert_eq!(
            std::fs::read_to_string(&runner).unwrap(),
            "// chosen parts\n"
        );
        assert_eq!(
            std::fs::metadata(&runner).unwrap().modified().unwrap(),
            before
        );
        // A development host's is generated anew, and the runner's too when
        // it is written for its build.
        assert!(
            std::fs::read_to_string(&host)
                .unwrap()
                .contains("set_ui_sets")
        );
        app.write_release_runners().unwrap();
        assert!(
            std::fs::read_to_string(&runner)
                .unwrap()
                .contains("set_ui_sets")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn the_generated_code_calls_the_entry_of_the_crate() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-app-ws-{}", std::process::id()));
        let app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.write_workspace().unwrap();
        app.write_web_lib(&app.workspace, &[]).unwrap();
        let read = |file: &str| std::fs::read_to_string(app.workspace.join(file)).unwrap();
        // GPUI's hosts are written only for a GPUI build, in a workspace of
        // their own, so other builds never resolve GPUI's crates.
        let manifest = read("Cargo.toml");
        assert!(!manifest.contains("gpui-"), "{manifest}");
        assert!(manifest.contains("[patch.crates-io]"), "{manifest}");
        assert!(manifest.contains("nsh-core = { path ="), "{manifest}");
        assert!(
            manifest.contains("exclude = [\"gpui\", \"tui\"]"),
            "{manifest}"
        );
        // The terminal's host too: nsh's releases before the terminal
        // backend have no crates for it to resolve.
        assert!(!manifest.contains("\"tui-host\""), "{manifest}");
        // The web runtime is built as nsh builds its own.
        assert!(manifest.contains("\"web\"]"), "{manifest}");
        assert!(manifest.contains("[profile.web]"), "{manifest}");
        let web = read("web/Cargo.toml");
        assert!(web.contains("crate-type = [\"cdylib\"]"), "{web}");
        assert!(web.contains("name = \"nsh_app_app_native_web\""), "{web}");
        assert!(web.contains("dev = [\"nsh-platform-web/dev\"]"), "{web}");
        let build = read("web/build.rs");
        assert!(build.contains("-zstack-size=8388608"), "{build}");
        // The web runtime: linkable, with a gate per set (`nsh/base`'s are
        // the runtime's own parts), which `nsh package` keeps when imported.
        assert!(
            web.contains("linkable = [\"nsh-platform-web/linkable\"]"),
            "{web}"
        );
        let lib = read("web/lib.rs");
        assert!(
            lib.contains("#[cfg(target_arch = \"wasm32\")]\nnsh_platform_web::ui_set!(nsh_ui_set_app_app_native, set_app_app_native());"),
            "{lib}"
        );
        assert!(!lib.contains("nsh_base::registry()"), "{lib}");
        assert!(!app.workspace.join("gpui").exists());
        assert_eq!(app.gpui_workspace().unwrap(), app.workspace.join("gpui"));
        assert!(read("gpui/Cargo.toml").contains("members = [\"gpui-host\"]"));
        assert!(!app.workspace.join("tui").exists());
        assert_eq!(app.tui_workspace().unwrap(), app.workspace.join("tui"));
        let tui = read("tui/Cargo.toml");
        assert!(tui.contains("members = [\"tui-host\"]"), "{tui}");
        assert!(tui.contains("[patch.crates-io]"), "{tui}");
        assert!(
            read("tui/tui-host/main.rs")
                .contains("vec![nsh_base::registry(), set_app_app_native()]")
        );
        for (file, cfg) in [
            ("test/main.rs", ""),
            ("ios-host/main.rs", "#[cfg(target_os = \"ios\")]\n"),
            ("ios-app/main.rs", "#[cfg(target_os = \"ios\")]\n"),
            ("linux-host/main.rs", "#[cfg(target_os = \"linux\")]\n"),
            ("linux-app/main.rs", "#[cfg(target_os = \"linux\")]\n"),
            ("macos-host/main.rs", "#[cfg(target_os = \"macos\")]\n"),
            ("macos-app/main.rs", "#[cfg(target_os = \"macos\")]\n"),
            ("windows-host/main.rs", "#[cfg(target_os = \"windows\")]\n"),
            ("windows-app/main.rs", "#[cfg(target_os = \"windows\")]\n"),
            (
                "gpui/gpui-host/main.rs",
                "#[cfg(any(target_os = \"linux\", target_os = \"macos\", windows))]\n",
            ),
            ("android/lib.rs", "#[cfg(target_os = \"android\")]\n"),
            ("web/lib.rs", "#[cfg(target_arch = \"wasm32\")]\n"),
        ] {
            let code = read(file);
            // The web runtime registers each set through its gate.
            let sets = if file == "web/lib.rs" {
                "set_app_app_native()".to_owned()
            } else {
                "vec![nsh_base::registry(), set_app_app_native()]".to_owned()
            };
            for line in [
                sets,
                format!(
                    "{cfg}fn set_app_app_native() -> nsh_core::element::Registry {{\n    #[allow(unused_imports)]\n    use app_app_native::*;\n    __nsh_native_module() // the crate app-native (nsh.json \"rust\")\n}}"
                ),
                format!(
                    "{cfg}#[allow(unused_imports)]\nuse nsh_core::element::__private::no_native_module as __nsh_native_module;"
                ),
            ] {
                assert!(code.contains(&line), "{file}: no {line:?} in\n{code}");
            }
        }
        for dir in [
            "describe",
            "test",
            "ios-host",
            "ios-app",
            "linux-host",
            "linux-app",
            "macos-host",
            "macos-app",
            "windows-host",
            "windows-app",
            "gpui/gpui-host",
            "tui/tui-host",
            "android",
            "web",
        ] {
            assert!(
                read(&format!("{dir}/Cargo.toml")).contains("\nnsh-core = "),
                "{dir}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_workspace_on_crates_io_names_no_terminal_crate_until_its_host_is_built() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-app-tui-{}", std::process::id()));
        let mut app = app(&dir, &[("app-native", dir.join("native"))], None);
        app.nsh = Nsh::Registry;
        // A host written by an earlier nsh into the main workspace.
        std::fs::create_dir_all(app.workspace.join("tui-host")).unwrap();
        app.write_workspace().unwrap();
        assert!(!app.workspace.join("tui-host").exists());
        // The main workspace's manifest and its members'.
        let mut main = std::fs::read_to_string(app.workspace.join("Cargo.toml")).unwrap();
        for entry in std::fs::read_dir(&app.workspace).unwrap() {
            let member = entry.unwrap().path().join("Cargo.toml");
            if let Ok(manifest) = std::fs::read_to_string(member) {
                main.push_str(&manifest);
            }
        }
        assert!(
            main.contains(&format!(
                "nsh-core = {{ version = \"={}\" }}",
                super::VERSION
            )),
            "{main}"
        );
        assert!(!main.contains("nsh-platform-tui"), "{main}");
        assert!(!main.contains("nsh-tui-host"), "{main}");
        let tui = std::fs::read_to_string(app.tui_workspace().unwrap().join("tui-host/Cargo.toml"))
            .unwrap();
        assert!(
            tui.contains(&format!(
                "nsh-platform-tui = {{ version = \"={}\" }}",
                super::VERSION
            )),
            "{tui}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_generated_registration_compiles_whatever_the_crates_export() {
        // `app_components()` as the hosts have it, built by `rustc` with
        // stand-ins for the platform's crate, nsh-core and two crates: one
        // exporting a function named as a parameter of the generated code
        // could be (`pub fn components`), one without native components.
        let dir = std::env::temp_dir().join(format!("nsh-rust-components-{}", std::process::id()));
        let app = app(
            &dir,
            &[
                ("charts", dir.join("native/charts")),
                ("app-storage", dir.join("native/storage")),
            ],
            None,
        );
        let generated = app.app_components("", "nsh_platform_windows", "windows");
        let source = format!(
            "mod nsh_platform_windows {{\n    pub struct Components(pub std::cell::Cell<u32>);\n}}\n\
             mod nsh_core {{\n    pub mod element {{\n        pub mod __private {{\n            \
             pub fn no_native_components<C>(_components: C) {{}}\n        }}\n    }}\n}}\n\
             mod app_charts {{\n    use crate::nsh_platform_windows::Components;\n    \
             pub fn components(components: &Components) {{\n        components.0.set(components.0.get() + 1);\n    }}\n    \
             pub fn __nsh_native_components_windows(registry: &Components) {{\n        components(registry)\n    }}\n}}\n\
             mod app_app_storage {{}}\n{generated}\n\
             fn main() {{\n    let components = nsh_platform_windows::Components(Default::default());\n    \
             app_components(&components);\n    assert_eq!(components.0.get(), 1, \"charts registers once, storage nothing\");\n}}\n"
        );
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("registration.rs");
        let exe = dir.join(format!("registration{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&file, &source).unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let built = std::process::Command::new(rustc)
            .args(["--edition", "2024", "--crate-type", "bin", "-o"])
            .arg(&exe)
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}\n{source}",
            String::from_utf8_lossy(&built.stderr)
        );
        let ran = std::process::Command::new(&exe).output().unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_generated_code_calls_the_entry_of_each_crate() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-two-{}", std::process::id()));
        let app = app(
            &dir,
            &[
                ("charts", dir.join("native/charts")),
                ("app-storage", dir.join("native/storage")),
            ],
            Some(super::RootConfig {
                component: "shell::Home".into(),
                appearance: None,
                app_id: None,
                status_bar: None,
                url_schemes: Vec::new(),
                links: None,
                window: None,
                application: None,
                capabilities: None,
                translations: None,
                app_info: "{}".into(),
            }),
        );
        app.write_workspace().unwrap();
        app.gpui_workspace().unwrap();
        app.write_web_lib(&app.workspace, &[]).unwrap();
        app.write_rust_web_lib(&app.workspace, &[]).unwrap();
        let read = |file: &str| std::fs::read_to_string(app.workspace.join(file)).unwrap();
        let sets = "vec![nsh_base::registry(), set_app_charts(), set_app_app_storage()]";
        for dir in [
            "test",
            "ios-host",
            "ios-app",
            "linux-host",
            "linux-app",
            "macos-host",
            "macos-app",
            "windows-host",
            "windows-app",
            "gpui/gpui-host",
            "android",
            "web",
            "rust-linux",
            "rust-macos",
            "rust-windows",
            "rust-ios",
            "rust-android",
            "rust-web",
            "rust-app",
        ] {
            let cargo = read(&format!("{dir}/Cargo.toml"));
            for (name, package, path) in [
                ("app_charts", "charts", "native/charts"),
                ("app_app_storage", "app-storage", "native/storage"),
            ] {
                let line = format!(
                    "\n{name} = {{ package = \"{package}\", path = {:?} }}\n",
                    dir_of(&app, path)
                );
                assert!(cargo.contains(&line), "{dir}: no {line:?} in\n{cargo}");
            }
            let file = if dir == "android"
                || dir.ends_with("web")
                || dir == "rust-android"
                || dir == "rust-app"
            {
                "lib.rs"
            } else {
                "main.rs"
            };
            let code = read(&format!("{dir}/{file}"));
            // A Rust app's runners and web runtime run no JS: they take
            // `nsh/base`'s core part only.
            let sets = if matches!(
                dir,
                "rust-web"
                    | "rust-android"
                    | "rust-linux"
                    | "rust-macos"
                    | "rust-windows"
                    | "rust-ios"
            ) {
                "vec![nsh_base::registry_of([nsh_base::parts::core as nsh_base::parts::Part]), set_app_charts(), set_app_app_storage()]"
            } else {
                sets
            };
            assert!(code.contains(sets), "{dir}: no {sets:?} in\n{code}");
            // Each crate's entry in its own function; one stand-in.
            for (name, package) in [("app_charts", "charts"), ("app_app_storage", "app-storage")] {
                let set = format!(
                    "fn set_{name}() -> nsh_core::element::Registry {{\n    #[allow(unused_imports)]\n    use {name}::*;\n    __nsh_native_module() // the crate {package} (nsh.json \"rust\")\n}}"
                );
                assert!(code.contains(&set), "{dir}: no {set:?} in\n{code}");
            }
            assert_eq!(
                code.matches("no_native_module as __nsh_native_module;")
                    .count(),
                1,
                "{dir}"
            );
            // The root is a component of the first crate listed.
            if dir.contains("rust-") {
                assert!(
                    code.contains("nsh_core::element::Root::of::<app_charts::shell::Home>()"),
                    "{dir}: {code}"
                );
            }
            // The desktops' standalone backends and iOS register each
            // crate's native components, over one stand-in that registers
            // nothing.
            match super::components_platform(dir) {
                Some(key) => {
                    let platform = format!("nsh_platform_{key}");
                    let set = format!("{platform}::set_components(app_components);");
                    assert!(code.contains(&set), "{dir}: no {set:?} in\n{code}");
                    let entry = format!("__nsh_native_components_{key}");
                    assert!(
                        code.contains(&format!(
                            "fn app_components(__nsh_components: &{platform}::Components) {{\n"
                        )),
                        "{dir}: {code}"
                    );
                    for (name, package) in
                        [("app_charts", "charts"), ("app_app_storage", "app-storage")]
                    {
                        let call = format!(
                            "    {{\n        #[allow(unused_imports)]\n        use {name}::*;\n        {entry}(__nsh_components); // the crate {package} (nsh.json \"rust\")\n    }}\n"
                        );
                        assert!(code.contains(&call), "{dir}: no {call:?} in\n{code}");
                    }
                    assert_eq!(
                        code.matches(&format!("no_native_components as {entry};"))
                            .count(),
                        1,
                        "{dir}"
                    );
                }
                None if dir == "android" || dir == "rust-android" => {
                    assert!(
                        code.contains("nsh::components!(app_components);"),
                        "{dir}: {code}"
                    );
                    assert!(
                        code.contains("fn app_components(__nsh_components: &nsh::Components) {\n"),
                        "{dir}: {code}"
                    );
                    for (name, package) in
                        [("app_charts", "charts"), ("app_app_storage", "app-storage")]
                    {
                        let call = format!(
                            "    {{\n        #[allow(unused_imports)]\n        use {name}::*;\n        __nsh_native_components_android(__nsh_components); // the crate {package} (nsh.json \"rust\")\n    }}\n"
                        );
                        assert!(code.contains(&call), "{dir}: no {call:?} in\n{code}");
                    }
                    assert_eq!(
                        code.matches("no_native_components as __nsh_native_components_android;")
                            .count(),
                        1,
                        "{dir}"
                    );
                }
                None => assert!(
                    !code.contains("set_components") && !code.contains("components!("),
                    "{dir}: {code}"
                ),
            }
        }
        for (dir, key) in [
            ("windows-host", Some("windows")),
            ("windows-app", Some("windows")),
            ("rust-windows", Some("windows")),
            ("macos-app", Some("macos")),
            ("rust-linux", Some("linux")),
            ("linux-host", Some("linux")),
            ("rust-ios", Some("ios")),
            ("ios-host", Some("ios")),
            ("ios-app", Some("ios")),
            ("gpui-host", None),
            ("android", None),
            ("web", None),
        ] {
            assert_eq!(super::components_platform(dir), key, "{dir}");
        }
        // The describe program: the app's sets only, and nsh-core.
        let describe = read("describe/main.rs");
        // Each set made whole and of its parts, which are kept when they
        // register the same.
        assert!(
            describe.contains("describe_split(&[set_app_charts, set_app_app_storage], &[split_app_charts, split_app_app_storage])"),
            "{describe}"
        );
        assert!(
            describe.contains(
                "fn split_app_charts() -> Option<nsh_core::element::description::Split> {\n    #[allow(unused_imports)]\n    use app_charts::*;\n    __nsh_native_module_split()\n}"
            ),
            "{describe}"
        );
        assert!(
            describe.contains("use nsh_core::element::__private::native_module_unsplit as __nsh_native_module_split;"),
            "{describe}"
        );
        let manifest = read("describe/Cargo.toml");
        let nsh: Vec<&str> = manifest
            .lines()
            .filter(|l| l.starts_with("nsh-"))
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        assert_eq!(nsh, ["nsh-core"], "{manifest}");
        assert!(
            manifest.contains("features = [\"declarations\"]"),
            "{manifest}"
        );
        assert!(manifest.contains("name = \"nsh-app-charts-aebab085-describe\""));
        // Named after its first crate and a digest of all of them: another
        // app's crates build apart.
        assert!(read("test/Cargo.toml").contains("name = \"nsh-app-charts-aebab085-test\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The describing program compiles the app's crates, whose `assets!`
    /// fail without nsh-core's `svg` when they ship an SVG: it turns `svg`
    /// on then, and only then.
    #[test]
    fn the_describe_program_has_svg_when_a_crate_ships_an_svg_asset() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-svg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let crate_dir = dir.join("native/icons");
        let app = app(&dir, &[("icons", crate_dir.clone())], None);
        let describe = || {
            app.write_workspace().unwrap();
            std::fs::read_to_string(app.workspace.join("describe/Cargo.toml")).unwrap()
        };
        std::fs::create_dir_all(crate_dir.join("assets/icons")).unwrap();
        std::fs::write(crate_dir.join("assets/logo.png"), b"").unwrap();
        let manifest = describe();
        assert!(
            manifest.contains("features = [\"declarations\"]"),
            "{manifest}"
        );
        std::fs::write(crate_dir.join("assets/icons/close.SVG"), b"<svg/>").unwrap();
        let manifest = describe();
        assert!(
            manifest.contains("features = [\"declarations\", \"svg\"]"),
            "{manifest}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The nshm in the Cargo graph of the app's crates are those it links,
    /// transitively, that depend on nsh-core and have a `#[native_module]`
    /// at their root, ordered by package; dev and build dependencies,
    /// crates without the entry and nsh's own are not.
    #[test]
    fn the_nshm_of_the_app_s_cargo_dependencies_are_found() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-cargo-nshm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let entry = |specifier: &str| {
            format!("#[native_module(\"{specifier}\")]\nfn native(r: &mut Registry) {{}}\n")
        };
        let core = "nsh-core = { path = \"../nsh-core\" }\n";
        write_crate(&dir.join("nsh-core"), "nsh-core", "", "");
        write_crate(&dir.join("probe"), "probe", &entry("probe"), core);
        write_crate(&dir.join("zeta"), "zeta", &entry("zeta"), core);
        write_crate(&dir.join("dev-only"), "dev-only", &entry("dev-only"), core);
        write_crate(
            &dir.join("build-only"),
            "build-only",
            &entry("build-only"),
            core,
        );
        // Its entry would not build without nsh-core.
        write_crate(&dir.join("no-core"), "no-core", &entry("no-core"), "");
        write_crate(
            &dir.join("shared"),
            "shared",
            "pub fn helper() {}\n",
            &format!("{core}probe = {{ path = \"../probe\" }}\n"),
        );
        write_crate(
            &dir.join("app"),
            "app",
            &entry("app"),
            &format!(
                "{core}zeta = {{ path = \"../zeta\" }}\nshared = {{ path = \"../shared\" }}\n\
                 no-core = {{ path = \"../no-core\" }}\n\n\
                 [dev-dependencies]\ndev-only = {{ path = \"../dev-only\" }}\n\n\
                 [build-dependencies]\nbuild-only = {{ path = \"../build-only\" }}\n"
            ),
        );
        let app = AppCrate::new("app".into(), dunce::canonicalize(dir.join("app")).unwrap());
        let found = super::cargo_nshm(std::slice::from_ref(&app)).unwrap();
        let canonical = |name: &str| dunce::canonicalize(dir.join(name)).unwrap();
        let mut probe = AppCrate::new("probe".into(), canonical("probe"));
        probe.link = Link::Cargo(None);
        let mut zeta = AppCrate::new("zeta".into(), canonical("zeta"));
        zeta.link = Link::Cargo(None);
        assert_eq!(
            found,
            vec![
                ("probe 0.1.0 (a Cargo dependency of app)".to_owned(), probe),
                ("zeta 0.1.0 (a Cargo dependency of app)".to_owned(), zeta),
            ]
        );
        // A crate whose graph has no nshm links nothing more.
        let shared = AppCrate::new("probe".into(), canonical("probe"));
        assert_eq!(super::cargo_nshm(&[shared]).unwrap(), Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A found nshm is linked from where Cargo takes it for the app.
    #[test]
    fn a_found_nshm_is_linked_from_its_cargo_source() {
        let source = |source: Option<&str>| {
            super::cargo_source(&serde_json::json!({
                "name": "acme", "version": "0.6.1", "source": source,
            }))
        };
        assert_eq!(source(None).unwrap(), None);
        for crates_io in [
            "registry+https://github.com/rust-lang/crates.io-index",
            "sparse+https://index.crates.io/",
        ] {
            assert_eq!(
                source(Some(crates_io)).unwrap().as_deref(),
                Some("version = \"0.6.1\"")
            );
        }
        assert_eq!(
            source(Some("sparse+https://example.com/index/"))
                .unwrap()
                .as_deref(),
            Some("version = \"0.6.1\", registry-index = \"sparse+https://example.com/index/\"")
        );
        assert_eq!(
            source(Some("registry+https://example.com/index"))
                .unwrap()
                .as_deref(),
            Some("version = \"0.6.1\", registry-index = \"https://example.com/index\"")
        );
        let sha = "0123456789abcdef0123456789abcdef01234567";
        for (git, keys) in [
            (
                format!("git+https://example.com/acme#{sha}"),
                "git = \"https://example.com/acme\"",
            ),
            (
                format!("git+https://example.com/acme?branch=dev#{sha}"),
                "git = \"https://example.com/acme\", branch = \"dev\"",
            ),
            (
                format!("git+https://example.com/acme?rev=0123456#{sha}"),
                "git = \"https://example.com/acme\", rev = \"0123456\"",
            ),
        ] {
            assert_eq!(source(Some(&git)).unwrap().as_deref(), Some(keys));
        }
        assert!(source(Some("local-registry+file:///x")).is_err());
    }

    /// A found nshm `nsh.json` lists as well is linked once, as it lists
    /// it; one that clashes with a listed crate fails as two listed would.
    #[test]
    fn a_found_nshm_is_linked_once() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-found-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let entry = |specifier: &str| {
            format!("#[native_module(\"{specifier}\")]\nfn native(r: &mut Registry) {{}}\n")
        };
        write_crate(&dir.join("native"), "app-native", &entry("app/native"), "");
        write_crate(&dir.join("installed"), "acme", &entry("acme"), "");
        write_crate(&dir.join("cargo/acme"), "acme", &entry("acme"), "");
        write_crate(&dir.join("cargo/local"), "app-native", &entry("local"), "");
        write_crate(&dir.join("cargo/same"), "same", &entry("app/native"), "");
        let krate = |package: &str, path: &str, link: Link| {
            let mut c = AppCrate::new(package.into(), dir.join(path));
            c.link = link;
            c
        };
        let native = krate("app-native", "native", Link::Listed);
        let installed = krate("acme", "installed", Link::Listed);
        let listed = || {
            vec![
                ("native".to_owned(), native.clone()),
                ("acme".to_owned(), installed.clone()),
            ]
        };
        let found = |c: AppCrate| (format!("{} (found)", c.package), c);
        let fetched = Link::Cargo(Some("version = \"0.6.1\"".into()));
        // The listed crate itself and the installed nshm's package.
        let crates = super::with_found(
            listed(),
            &[installed.name()],
            vec![
                found(krate("acme", "cargo/acme", fetched.clone())),
                found(krate("app-native", "native", Link::Cargo(None))),
            ],
        )
        .unwrap();
        assert_eq!(crates, vec![native.clone(), installed.clone()]);
        // Another crate of a listed one's package.
        let error = super::with_found(
            listed(),
            &[installed.name()],
            vec![found(krate("app-native", "cargo/local", Link::Cargo(None)))],
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("are both the package `app-native`"),
            "{error}"
        );
        // Another crate of a listed one's specifier.
        let error = super::with_found(
            listed(),
            &[installed.name()],
            vec![found(krate("same", "cargo/same", fetched))],
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("native and same (found) both have `#[native_module(\"app/native\")]`"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The generated code links a found nshm from its source, with only the
    /// features the app's crates turn on, and calls its entries after the
    /// listed crates'; built optimized when Cargo fetches it.
    #[test]
    fn the_generated_code_calls_the_entries_of_found_nshm() {
        let dir = std::env::temp_dir().join(format!("nsh-rust-found-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = app(&dir, &[("app-native", dir.join("native"))], None);
        let mut probe = AppCrate::new("probe".into(), dir.join("probe"));
        probe.link = Link::Cargo(None);
        let mut extra = AppCrate::new("acme-extra".into(), dir.join("registry/acme-extra"));
        extra.link = Link::Cargo(Some("version = \"0.6.1\"".into()));
        app.crates.extend([probe, extra]);
        app.write_workspace().unwrap();
        let read = |file: &str| std::fs::read_to_string(app.workspace.join(file)).unwrap();
        let cargo = read("macos-host/Cargo.toml");
        for line in [
            format!(
                "\napp_app_native = {{ package = \"app-native\", path = {:?} }}\n",
                dir_of(&app, "native")
            ),
            format!(
                "\napp_probe = {{ package = \"probe\", path = {:?}, default-features = false }}\n",
                dir_of(&app, "probe")
            ),
            "\napp_acme_extra = { package = \"acme-extra\", version = \"0.6.1\", default-features = false }\n"
                .to_owned(),
        ] {
            assert!(cargo.contains(&line), "no {line:?} in\n{cargo}");
        }
        let main = read("macos-host/main.rs");
        assert!(
            main.contains("vec![nsh_base::registry(), set_app_app_native(), set_app_probe(), set_app_acme_extra()]"),
            "{main}"
        );
        assert!(
            main.contains(
                "    use app_acme_extra::*;\n    __nsh_native_module() // the crate acme-extra (a Cargo dependency of the app's crates)\n"
            ),
            "{main}"
        );
        let manifest = read("Cargo.toml");
        assert!(
            manifest.contains("[profile.dev.package.\"probe\"]"),
            "{manifest}"
        );
        assert!(!manifest.contains("acme-extra"), "{manifest}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cli_reads_the_description_of_the_app_s_crates() {
        use nsh_core::element::description::{Description, SetDescription};
        let crates = |packages: &[&str]| -> Vec<AppCrate> {
            packages
                .iter()
                .map(|p| AppCrate::new((*p).into(), PathBuf::from("/app").join(p)))
                .collect()
        };
        // The set of the crate at `entry` in `"rust"`.
        let set = |specifier: &'static str, entry: usize| -> SetDescription {
            SetDescription {
                entry,
                ..nsh_core::element::Registry::ui_set(specifier).into()
            }
        };
        let text = |sets: Vec<SetDescription>| {
            Description {
                nsh: super::VERSION.into(),
                sets,
                ..Description::default()
            }
            .to_json()
        };
        let read = |text: &str, packages: &[&str]| {
            super::read_description(text, &crates(packages), "the Rust crates")
                .map_err(|e| e.to_string())
        };
        let two = text(vec![set("app/charts", 0), set("app/storage", 1)]);
        let (sets, splits) = read(&two, &["charts", "storage"]).unwrap();
        assert_eq!(sets[1].specifier, "app/storage");
        assert!(splits.iter().all(|s| s.parts.is_empty()));
        // A set of each crate, and of no other.
        assert_eq!(
            read(&two, &["charts"]).unwrap_err(),
            "the description of the Rust crates has a UI set (\"app/storage\") of crate 2 for 1 crates"
        );
        assert!(
            read(&text(vec![set("app/charts", 0)]), &["charts", "storage"])
                .unwrap_err()
                .starts_with("the crate storage has no UI set of its own")
        );
        // Another nsh's description.
        let mut other = Description::from_json(&two).unwrap();
        other.nsh = "0.0.1".into();
        let error = read(&other.to_json(), &["charts", "storage"]).unwrap_err();
        assert!(
            error.contains("described by nsh 0.0.1 and this nsh is"),
            "{error}"
        );
        assert!(
            read("{\"format\": 0}", &["charts"])
                .unwrap_err()
                .starts_with("the description of the Rust crates: the description is in format 0")
        );
        // A specifier of nsh's own or of another crate.
        for nsh in ["nsh/base", "nsh", "nsh/mobile"] {
            let error = read(&text(vec![set(nsh, 0)]), &["charts"]).unwrap_err();
            assert!(
                error.contains(&format!(
                    "the crate charts is imported as {nsh:?}, one of nsh's own modules"
                )),
                "{error}"
            );
        }
        let error = read(
            &text(vec![set("app/charts", 0), set("app/charts", 1)]),
            &["charts", "storage"],
        )
        .unwrap_err();
        assert!(
            error.contains("the crates charts and storage are both imported as \"app/charts\""),
            "{error}"
        );
    }

    /// Reads the description of `sets` (the crates' entries' registries) for
    /// crates named `packages`, as `nsh` reads the describe program's.
    fn read_sets(
        sets: &[nsh_core::element::Registry],
        packages: &[&str],
    ) -> Result<Vec<nsh_core::element::description::SetDescription>, String> {
        let crates: Vec<AppCrate> = packages
            .iter()
            .map(|p| AppCrate::new((*p).into(), PathBuf::from("/app").join(p)))
            .collect();
        let text = nsh_core::element::description::Description::of(sets).to_json();
        super::read_description(&text, &crates, "the Rust crates")
            .map(|(sets, _)| sets)
            .map_err(|e| e.to_string())
    }

    /// Sets a crate serves besides its own (`Registry::serve`, its
    /// submodules), in the description `nsh` reads: each of the crate
    /// serving it.
    mod served_sets {
        use nsh_core::{element::Registry, prelude::*};

        use super::read_sets;

        /// A library's component.
        #[component]
        fn Chip() -> impl IntoElement {
            view()
        }

        /// A library's set, as its crate's `set()` makes it.
        fn library() -> Registry {
            let mut set = Registry::ui_set("acme/ui");
            set.register::<Chip>();
            set
        }

        fn serving(specifier: &'static str, set: Registry) -> Registry {
            let mut own = Registry::ui_set(specifier);
            own.serve(set);
            own
        }

        fn specifiers(
            sets: &[nsh_core::element::description::SetDescription],
        ) -> Vec<(&str, usize)> {
            sets.iter()
                .map(|s| (s.specifier.as_str(), s.entry))
                .collect()
        }

        #[test]
        fn a_crate_serves_a_library_set_and_its_submodules() {
            let mut app = serving("app/native", library());
            app.submodule(Registry::ui_set("app/native/charts"));
            let sets = read_sets(&[app], &["app-native"]).unwrap();
            assert_eq!(
                specifiers(&sets),
                [("app/native", 0), ("app/native/charts", 0), ("acme/ui", 0)]
            );
        }

        #[test]
        fn two_crates_serving_one_library_serve_it_once() {
            let sets = read_sets(
                &[serving("app/a", library()), serving("app/b", library())],
                &["a", "b"],
            )
            .unwrap();
            assert_eq!(
                specifiers(&sets),
                [("app/a", 0), ("acme/ui", 0), ("app/b", 1)]
            );
        }

        #[test]
        fn a_crate_listed_and_served_is_refused() {
            // The library's crate in "rust" too, after a crate serving it:
            // its set is the one served.
            let error = read_sets(&[serving("app/a", library()), library()], &["a", "acme-ui"])
                .unwrap_err();
            assert!(
                error.starts_with(
                    "the crate acme-ui has no UI set of its own: another crate of the app has the same set"
                ),
                "{error}"
            );
        }

        #[test]
        fn a_served_set_of_nsh_is_refused() {
            for nsh in ["nsh/base", "nsh/base/plot", "nsh/mobile"] {
                let error = read_sets(
                    &[serving("app/native", Registry::ui_set(nsh))],
                    &["app-native"],
                )
                .unwrap_err();
                assert_eq!(
                    error,
                    format!(
                        "the crate app-native serves {nsh:?}, one of nsh's own modules: nsh serves it already"
                    )
                );
            }
        }
    }

    /// Two sets registering one component: refused as the description is
    /// read, naming both, before anything is built with them.
    mod duplicate_components {
        use nsh_core::{element::Registry, prelude::*};

        use super::read_sets;

        /// Registered by two sets.
        #[component]
        fn Chip() -> impl IntoElement {
            view()
        }

        fn with_chip(specifier: &'static str) -> Registry {
            let mut set = Registry::ui_set(specifier);
            set.register::<Chip>();
            set
        }

        const CHIP: &str = "nsh::rust_app::tests::duplicate_components::Chip";

        #[test]
        fn a_component_of_two_crates_sets_is_refused() {
            let error = read_sets(
                &[with_chip("app/native"), with_chip("app/other")],
                &["a", "b"],
            )
            .unwrap_err();
            assert_eq!(
                error,
                format!(
                    "component `{CHIP}` is registered by both `app/native` and `app/other`: register it in one set; a library's set is served with `Registry::serve`"
                )
            );
        }

        #[test]
        fn a_component_of_a_crates_set_and_a_set_it_serves_is_refused() {
            let mut app = with_chip("app/native");
            app.serve(with_chip("acme/ui"));
            let error = read_sets(&[app], &["app-native"]).unwrap_err();
            assert_eq!(
                error,
                format!(
                    "component `{CHIP}` is registered by both `app/native` and `acme/ui`: register it in one set; a library's set is served with `Registry::serve`"
                )
            );
        }

        #[test]
        fn a_component_of_nsh_base_is_refused_in_an_app_set() {
            let mut app = Registry::ui_set("app/native");
            app.register::<nsh_base::Button>();
            let error = read_sets(&[app], &["app-native"]).unwrap_err();
            assert!(
                error.contains("is registered by both `nsh/base` and `app/native`"),
                "{error}"
            );
        }
    }

    /// The web runtime names a gate after a set's specifier and a part's
    /// name, writing some characters alike: two that come out the same are
    /// refused, naming both.
    #[test]
    fn two_sets_or_parts_of_one_web_gate_are_refused() {
        use nsh_core::element::{Registry, description::Description};
        let crates: Vec<AppCrate> = ["ui", "other"]
            .iter()
            .map(|p| AppCrate::new((*p).into(), PathBuf::from("/app").join(p)))
            .collect();
        // As the describe program writes it: each set's parts under a key
        // of their own.
        let read = |sets: &[(&'static str, &[&str])]| {
            let registries: Vec<Registry> = sets.iter().map(|(s, _)| Registry::ui_set(s)).collect();
            let mut value: serde_json::Value =
                serde_json::from_str(&Description::of(&registries).to_json()).unwrap();
            for (i, (_, parts)) in sets.iter().enumerate() {
                let parts: Vec<serde_json::Value> = parts
                    .iter()
                    .map(|p| serde_json::json!({ "name": p, "exports": [] }))
                    .collect();
                if !parts.is_empty() {
                    value["sets"][i]["parts"] = parts.into();
                }
            }
            super::read_description(&value.to_string(), &crates, "the Rust crates")
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        // `nsh_ui_set_app_ui__button` twice: a part and a whole set.
        let error = read(&[("app/ui", &["button"]), ("app/ui--button", &[])]).unwrap_err();
        assert!(
            error.contains("the part \"button\" of the UI set \"app/ui\" of the crate ui and the UI set \"app/ui--button\" of the crate other have the same name in the web runtime, `nsh_ui_set_app_ui__button`"),
            "{error}"
        );
        // `nsh_ui_set_app_ui___x` twice: two parts.
        let error = read(&[("app/ui", &["_x"]), ("app/ui_", &["x"])]).unwrap_err();
        assert!(error.contains("`nsh_ui_set_app_ui___x`"), "{error}");
        // Two whole sets written alike.
        let error = read(&[("app/ui", &[]), ("app-ui", &[])]).unwrap_err();
        assert!(error.contains("`nsh_ui_set_app_ui`"), "{error}");
        assert_eq!(
            read(&[("app/ui", &["button", "dialog"]), ("app/other", &[])]),
            Ok(())
        );
    }

    /// The directory `path` of the app's crates, as the generated code
    /// names it.
    fn dir_of(app: &RustApp, path: &str) -> String {
        app.workspace
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .join(path)
            .to_string_lossy()
            .into_owned()
    }

    /// The names of the generated crates and their binaries
    /// ([`super::bin_name`]).
    mod crate_names {
        use super::super::bin_name;

        /// The twelve bridges of the app that found the bug.
        const BRIDGES: [&str; 12] = [
            "shell-bridge",
            "feed-bridge",
            "media-bridge",
            "auth-bridge",
            "storage-bridge",
            "network-bridge",
            "camera-bridge",
            "location-bridge",
            "share-bridge",
            "payments-bridge",
            "analytics-bridge",
            "notifications-bridge",
        ];

        /// What the generated crates are for, the longest included.
        const WHATS: [&str; 4] = ["describe", "test", "rust-android", "tui-host"];

        #[test]
        fn one_crate_keeps_its_name() {
            assert_eq!(
                bin_name(&["gallery-native"], "describe"),
                "nsh-app-gallery-native-describe"
            );
        }

        #[test]
        fn several_crates_name_the_first_and_a_digest() {
            assert_eq!(
                bin_name(&["charts", "storage"], "describe"),
                "nsh-app-charts-ef5aa537-describe"
            );
            let name = bin_name(&BRIDGES, "describe");
            assert!(name.starts_with("nsh-app-shell-bridge-"), "{name}");
            assert!(name.ends_with("-describe"), "{name}");
        }

        #[test]
        fn names_stay_short_however_many_crates() {
            for count in [1, 2, 12] {
                for what in WHATS {
                    let name = bin_name(&BRIDGES[..count], what);
                    assert!(name.len() <= 42, "{count} crates: {name} ({})", name.len());
                }
            }
            // As short with twelve crates as with two.
            assert_eq!(
                bin_name(&BRIDGES[..2], "describe").len(),
                bin_name(&BRIDGES, "describe").len()
            );
        }

        #[test]
        fn names_are_stable() {
            assert_eq!(bin_name(&BRIDGES, "test"), bin_name(&BRIDGES, "test"));
            // The digest is of the packages, whatever their order.
            let mut reordered = BRIDGES;
            reordered[1..].reverse();
            assert_eq!(bin_name(&reordered, "test"), bin_name(&BRIDGES, "test"));
        }

        #[test]
        fn names_are_distinct() {
            let mut names = Vec::new();
            for count in 1..=BRIDGES.len() {
                for what in WHATS {
                    names.push(bin_name(&BRIDGES[..count], what));
                }
            }
            // The same first crate with other crates beside it.
            names.push(bin_name(&["shell-bridge", "other-bridge"], "describe"));
            // The same crates, another first.
            names.push(bin_name(&["feed-bridge", "shell-bridge"], "describe"));
            let count = names.len();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), count, "{names:#?}");
        }

        #[test]
        fn names_keep_the_prefix() {
            for count in [1, 2, 12] {
                let name = bin_name(&BRIDGES[..count], "describe");
                assert!(name.starts_with("nsh-app-"), "{name}");
            }
        }
    }

    #[test]
    fn an_nshm_links_with_the_features_the_app_turns_on() {
        let extra = AppCrate::new("nsh-extra".into(), PathBuf::from("/cache/nsh-extra"));
        assert_eq!(
            extra.dependency(),
            r#"app_nsh_extra = { package = "nsh-extra", path = "/cache/nsh-extra" }"#
        );
        let extra = extra.with_features(vec!["camera".into(), "push".into()]);
        assert_eq!(
            extra.dependency(),
            r#"app_nsh_extra = { package = "nsh-extra", path = "/cache/nsh-extra", features = ["camera", "push"] }"#
        );
    }
}

#[cfg(test)]
mod stale_nsh_core_tests {
    use super::stale_nsh_core;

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
            &described,
        );
        let mut resolved_split = std::collections::BTreeMap::new();
        resolved_split.insert(
            "acme-ui".to_owned(),
            "split_acme_ui = { package = \"acme-ui\", path = \"../acme-ui\", default-features = false }".to_owned(),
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
            release_main.contains("split_acme_ui::set_of([split_acme_ui::parts::button as split_acme_ui::parts::Part])"),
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
}
