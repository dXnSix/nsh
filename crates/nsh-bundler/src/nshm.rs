//! The TSX of an app's nshm (NSH modules): what `nsh.lock` says each
//! installed nshm exports to TSX, by specifier, and where it is installed.
//!
//! The CLI resolves, installs and locks nshm (`crates/nsh-cli/src/nshm`);
//! the bundler only reads the lock, so a build takes the locked copies and
//! nothing else. An nshm's TSX is compiled into the app's bundle as the
//! app's own modules are: it ships in the app's bytecode and its signed
//! packages, never loaded from the installation at run time.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

/// `nsh.lock`, beside the app's `nsh.json`.
pub const LOCK: &str = "nsh.lock";

/// NSH's home: `NSH_HOME`, else `~/.nsh` (`%USERPROFILE%\.nsh` on Windows).
pub fn home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NSH_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        std::env::var_os("HOME")
    };
    home.filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".nsh"))
}

/// Where nshm are installed, one directory per version, shared by every
/// app on the machine: `<home>/nshms`.
pub fn installed_dir() -> Option<PathBuf> {
    home().map(|h| h.join("nshms"))
}

/// The TSX exports of the nshm the app uses — from `nsh.lock` and from
/// Cargo-linked `nshm` crates (normal transitive dependencies of `nsh.json`
/// `"rust"` crates and Rust packages in `nsh.lock`): each specifier with its
/// entry file. `nsh.lock` wins on duplicate specifiers.
pub fn exports(app: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = lock_exports(app)?;
    let mut seen: BTreeSet<String> = out.iter().map(|(s, _)| s.clone()).collect();
    for pkg in cargo_nshm_packages(app)? {
        for (specifier, path) in pkg.exports {
            if seen.insert(specifier.clone()) {
                out.push((specifier, path));
            }
        }
    }
    Ok(out)
}

fn lock_exports(app: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let Ok(text) = std::fs::read_to_string(app.join(LOCK)) else {
        return Ok(Vec::new());
    };
    let lock: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{LOCK} is not JSON: {e}"))?;
    let Some(packages) = lock.get("packages").and_then(|p| p.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for package in packages {
        let Some(exports) = package.get("exports").and_then(|e| e.as_object()) else {
            continue;
        };
        let name = package["name"].as_str().unwrap_or_default();
        let dir = match (package["path"].as_str(), package["dir"].as_str()) {
            (Some(path), _) => app.join(path),
            (None, Some(dir)) => installed_dir()
                .ok_or("no home directory to find nshm in: set NSH_HOME")?
                .join(dir),
            (None, None) => return Err(format!("{LOCK}: {name} has no \"dir\"")),
        };
        for (specifier, file) in exports {
            let Some(file) = file.as_str() else {
                return Err(format!(
                    "{LOCK}: {name}: exports: {specifier} is not a path"
                ));
            };
            let path = dir.join(file);
            if !path.is_file() {
                return Err(format!(
                    "{name}: {} is not installed (run an nsh command in the app to install what {LOCK} names)",
                    path.display()
                ));
            }
            out.push((specifier.clone(), path));
        }
    }
    Ok(out)
}

/// The Rust modules of the nshm the lock in `app` holds: each package's
/// name with its `#[native_module]` specifier. Their hosts serve them where
/// the app links them; a build whose UI sets lack one is for a target the
/// app leaves it out of (its `"dependencies"` entry's `"targets"`).
pub fn modules(app: &Path) -> Result<Vec<(String, String)>, String> {
    let Ok(text) = std::fs::read_to_string(app.join(LOCK)) else {
        return Ok(Vec::new());
    };
    let lock: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{LOCK} is not JSON: {e}"))?;
    let Some(packages) = lock.get("packages").and_then(|p| p.as_array()) else {
        return Ok(Vec::new());
    };
    Ok(packages
        .iter()
        .filter_map(|p| {
            let module = p.get("module")?.as_str()?;
            Some((p["name"].as_str()?.to_owned(), module.to_owned()))
        })
        .collect())
}

/// The default theme documents of the nshm the app uses — from `nsh.lock` and
/// from Cargo-linked `nshm` crates: each package name with its resolved token
/// file path. `nsh.lock` wins on duplicate packages or token files.
pub fn tokens(app: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = lock_tokens(app)?;
    let mut seen_names: BTreeSet<String> = out.iter().map(|(n, _)| n.clone()).collect();
    let mut seen_paths: BTreeSet<PathBuf> = out
        .iter()
        .map(|(_, p)| dunce::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    for pkg in cargo_nshm_packages(app)? {
        if let Some(path) = pkg.tokens {
            let canon = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen_names.insert(pkg.name.clone()) && seen_paths.insert(canon) {
                out.push((pkg.name, path));
            }
        }
    }
    Ok(out)
}

fn lock_tokens(app: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let Ok(text) = std::fs::read_to_string(app.join(LOCK)) else {
        return Ok(Vec::new());
    };
    let lock: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{LOCK} is not JSON: {e}"))?;
    let Some(packages) = lock.get("packages").and_then(|p| p.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for package in packages {
        let Some(tokens_val) = package.get("tokens") else {
            continue;
        };
        let name = package["name"].as_str().unwrap_or_default();
        let Some(file) = tokens_val.as_str() else {
            return Err(format!("{LOCK}: {name}: \"tokens\" is not a path"));
        };
        if file.is_empty()
            || Path::new(file).is_absolute()
            || file.split(['/', '\\']).any(|p| p == "..")
        {
            return Err(format!(
                "{LOCK}: {name}: tokens: {file:?} is not a relative file inside the nshm"
            ));
        }
        let dir = match (package["path"].as_str(), package["dir"].as_str()) {
            (Some(path), _) => app.join(path),
            (None, Some(dir)) => installed_dir()
                .ok_or("no home directory to find nshm in: set NSH_HOME")?
                .join(dir),
            (None, None) => return Err(format!("{LOCK}: {name} has no \"dir\"")),
        };
        let path = dir.join(file);
        if !path.is_file() {
            return Err(format!(
                "{name}: {} is not installed (run an nsh command in the app to install what {LOCK} names)",
                path.display()
            ));
        }
        out.push((name.to_owned(), path));
    }
    Ok(out)
}

/// One asset file shipped by an nshm package (`@<package>/<rel>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageAsset {
    /// Package name (without leading `@`).
    pub package: String,
    /// Logical path among the app's assets: `@<package>/<rel>` (`/`-separated).
    pub path: String,
    /// Physical file on disk.
    pub source: PathBuf,
}

fn validate_assets_dir(dir: &str, what: &str) -> Result<(), String> {
    let bad = dir.is_empty()
        || Path::new(dir).is_absolute()
        || dir.split(['/', '\\']).any(|p| p == "..")
        || Path::new(dir).components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
    if bad {
        return Err(format!(
            "{what}: assets: {dir:?} is not a relative directory inside the nshm"
        ));
    }
    Ok(())
}

/// The asset directories of the nshm packages locked in `app`'s `nsh.lock`:
/// each package name with its resolved assets directory on disk.
///
/// Reads `"assets"` from each `nsh.lock` entry first; for non-Rust packages
/// whose lock entry omits `"assets"`, falls back to `<pkg>/nsh.json` `"assets"`
/// or an implicit `<pkg>/assets/` directory containing `assets.toml` when no
/// `Cargo.toml` is present.
pub fn asset_dirs(app: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let Ok(text) = std::fs::read_to_string(app.join(LOCK)) else {
        return Ok(Vec::new());
    };
    let lock: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{LOCK} is not JSON: {e}"))?;
    let Some(packages) = lock.get("packages").and_then(|p| p.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for package in packages {
        let name = package["name"].as_str().unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let has_locked_assets = package.get("assets").is_some();
        let pkg_dir = match (package["path"].as_str(), package["dir"].as_str()) {
            (Some(path), _) => app.join(path),
            (None, Some(dir)) => installed_dir()
                .ok_or("no home directory to find nshm in: set NSH_HOME")?
                .join(dir),
            (None, None) => {
                if has_locked_assets {
                    return Err(format!("{LOCK}: {name} has no \"dir\""));
                }
                continue;
            }
        };
        let rel = if let Some(assets_val) = package.get("assets") {
            let Some(rel) = assets_val.as_str() else {
                return Err(format!("{LOCK}: {name}: \"assets\" is not a path"));
            };
            validate_assets_dir(rel, &format!("{LOCK}: {name}"))?;
            Some((rel.to_owned(), true))
        } else if package.get("module").is_none() {
            let from_manifest = std::fs::read_to_string(pkg_dir.join("nsh.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("assets").cloned());
            if let Some(assets_val) = from_manifest {
                let Some(rel) = assets_val.as_str() else {
                    return Err(format!("{name}: nsh.json: \"assets\" is not a path"));
                };
                validate_assets_dir(rel, &format!("{name}: nsh.json"))?;
                Some((rel.to_owned(), true))
            } else if !pkg_dir.join("Cargo.toml").is_file()
                && pkg_dir.join("assets").join("assets.toml").is_file()
            {
                Some(("assets".to_owned(), false))
            } else {
                None
            }
        } else {
            None
        };
        let Some((rel, required)) = rel else {
            continue;
        };
        let dir = pkg_dir.join(&rel);
        if !dir.is_dir() {
            if required {
                return Err(format!(
                    "{name}: {} is not installed (run an nsh command in the app to install what {LOCK} names)",
                    dir.display()
                ));
            }
            continue;
        }
        out.push((name.to_owned(), dir));
    }
    Ok(out)
}

fn collect_asset_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("read {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        if file_type.is_dir() {
            collect_asset_files(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("asset path {}: {e}", path.display()))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if !rel_str.is_empty() {
                out.push((rel_str, path));
            }
        }
    }
    Ok(())
}

/// All asset files shipped by nshm packages locked in `app`'s `nsh.lock`,
/// published under `@<package>/<rel>`. Hidden files (starting with `.`) are
/// skipped, matching `assets!()`.
pub fn assets(app: &Path) -> Result<Vec<PackageAsset>, String> {
    let mut out = Vec::new();
    for (package, dir) in asset_dirs(app)? {
        let mut files = Vec::new();
        collect_asset_files(&dir, &dir, &mut files)?;
        for (rel, source) in files {
            out.push(PackageAsset {
                path: format!("@{package}/{rel}"),
                package: package.clone(),
                source,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    Ok(out)
}

/// Optional `"sideEffects"` declaration of a TSX nshm (`nsh.json` and `nsh.lock`):
/// `false` means no module in the nshm has top-level side effects; `true` preserves
/// default Rolldown analysis; a list of relative paths or globs names the files
/// inside the nshm that have side effects (all other files in the nshm are
/// side-effect-free).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideEffects {
    /// `false` marks all files in the nshm side-effect-free; `true` keeps default analysis.
    Bool(bool),
    /// Relative paths or globs inside the nshm that have side effects; all other files are pure.
    Paths(Vec<String>),
}

impl SideEffects {
    /// Parses and validates a JSON `"sideEffects"` value (`bool` or array of relative
    /// file paths / glob patterns inside the nshm).
    pub fn parse(value: &serde_json::Value, what: &str) -> Result<Self, String> {
        match value {
            serde_json::Value::Bool(b) => Ok(Self::Bool(*b)),
            serde_json::Value::Array(items) => {
                let mut paths = Vec::with_capacity(items.len());
                for item in items {
                    let Some(s) = item.as_str() else {
                        return Err(format!(
                            "{what}: \"sideEffects\" entries must be relative path or glob strings"
                        ));
                    };
                    if s.is_empty()
                        || Path::new(s).is_absolute()
                        || s.split(['/', '\\']).any(|p| p == "..")
                    {
                        return Err(format!(
                            "{what}: sideEffects: {s:?} is not a relative path inside the nshm"
                        ));
                    }
                    paths.push(s.to_owned());
                }
                Ok(Self::Paths(paths))
            }
            _ => Err(format!(
                "{what}: \"sideEffects\" must be a boolean or an array of relative paths"
            )),
        }
    }

    /// Evaluates side effects for a file at `rel` (slash-separated path relative to
    /// the nshm's root directory): `Some(false)` marks the file side-effect-free,
    /// `Some(true)` marks it as having side effects, and `None` falls back to default
    /// analysis.
    pub fn matches_relative(&self, rel: &str) -> Option<bool> {
        match self {
            Self::Bool(false) => Some(false),
            Self::Bool(true) => None,
            Self::Paths(patterns) => {
                let rel = rel.strip_prefix("./").unwrap_or(rel);
                let has = patterns.iter().any(|p| glob_matches(p, rel));
                Some(has)
            }
        }
    }
}

/// Glob matcher for `"sideEffects"` path patterns (`*`, `**`, `?`).
/// Patterns without `/` match either the full relative path or the basename
/// (matching webpack/Rolldown `package.json#sideEffects` semantics, e.g. `"*.css"`).
fn glob_matches(pattern: &str, rel: &str) -> bool {
    let norm_pat = pattern.replace('\\', "/");
    let norm_pat = norm_pat.strip_prefix("./").unwrap_or(&norm_pat);
    let (pat_cmp, rel_cmp) = if cfg!(windows) {
        (norm_pat.to_ascii_lowercase(), rel.to_ascii_lowercase())
    } else {
        (norm_pat.to_owned(), rel.to_owned())
    };
    if !pat_cmp.contains('/') {
        let base = rel_cmp.rsplit('/').next().unwrap_or(&rel_cmp);
        if glob_match_bytes(pat_cmp.as_bytes(), base.as_bytes()) {
            return true;
        }
    }
    glob_match_bytes(pat_cmp.as_bytes(), rel_cmp.as_bytes())
}

fn glob_match_bytes(pat: &[u8], text: &[u8]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0;
    let mut star_cross_slash = false;
    while ti < text.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            let mut cross = false;
            while pi < pat.len() && pat[pi] == b'*' {
                if pi + 1 < pat.len() && pat[pi + 1] == b'*' {
                    cross = true;
                }
                pi += 1;
            }
            if cross && pi < pat.len() && pat[pi] == b'/' {
                // `**/` can match zero path segments as well as one or more.
                if glob_match_bytes(&pat[pi + 1..], &text[ti..]) {
                    return true;
                }
            }
            star_pi = Some(pi);
            star_ti = ti;
            star_cross_slash = cross;
        } else if pi < pat.len() && (pat[pi] == text[ti] || (pat[pi] == b'?' && text[ti] != b'/')) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            if !star_cross_slash && text[star_ti] == b'/' {
                return false;
            }
            star_ti += 1;
            ti = star_ti;
            pi = sp;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

/// The `"sideEffects"` declarations of the nshm the app uses — from `nsh.lock`
/// and from Cargo-linked `nshm` crates: each package's root directory with its
/// [`SideEffects`] setting (skipping packages with no declaration or
/// `"sideEffects": true`). Reads `"sideEffects"` from the lock entry first,
/// falling back to `<package_dir>/nsh.json` when absent from the lock.
pub fn side_effects(app: &Path) -> Result<Vec<(PathBuf, SideEffects)>, String> {
    let mut out = lock_side_effects(app)?;
    let mut seen_dirs: BTreeSet<PathBuf> = out
        .iter()
        .map(|(d, _)| dunce::canonicalize(d).unwrap_or_else(|_| d.clone()))
        .collect();
    for pkg in cargo_nshm_packages(app)? {
        if let Some(se) = pkg.side_effects
            && se != SideEffects::Bool(true)
        {
            let canon = dunce::canonicalize(&pkg.dir).unwrap_or_else(|_| pkg.dir.clone());
            if seen_dirs.insert(canon) {
                out.push((pkg.dir, se));
            }
        }
    }
    Ok(out)
}

fn lock_side_effects(app: &Path) -> Result<Vec<(PathBuf, SideEffects)>, String> {
    let Ok(text) = std::fs::read_to_string(app.join(LOCK)) else {
        return Ok(Vec::new());
    };
    let lock: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{LOCK} is not JSON: {e}"))?;
    let Some(packages) = lock.get("packages").and_then(|p| p.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for package in packages {
        let name = package["name"].as_str().unwrap_or_default();
        let dir = match (package["path"].as_str(), package["dir"].as_str()) {
            (Some(path), _) => app.join(path),
            (None, Some(dir)) => installed_dir()
                .ok_or("no home directory to find nshm in: set NSH_HOME")?
                .join(dir),
            (None, None) => continue,
        };
        let value = match package.get("sideEffects") {
            Some(v) => Some((v.clone(), format!("{LOCK}: {name}"))),
            None => std::fs::read_to_string(dir.join("nsh.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| {
                    v.get("sideEffects")
                        .cloned()
                        .map(|se| (se, format!("{name}: nsh.json")))
                }),
        };
        let Some((value, what)) = value else {
            continue;
        };
        let parsed = SideEffects::parse(&value, &what)?;
        if parsed != SideEffects::Bool(true) {
            out.push((dir, parsed));
        }
    }
    Ok(out)
}

/// One Cargo-linked `nshm` package discovered via `cargo metadata` whose crate
/// directory carries an `nsh.json` manifest with `"exports"`, `"tokens"`, or
/// `"sideEffects"`.
#[derive(Debug, Clone)]
struct CargoNshmPackage {
    name: String,
    dir: PathBuf,
    exports: BTreeMap<String, PathBuf>,
    tokens: Option<PathBuf>,
    side_effects: Option<SideEffects>,
}

#[derive(Debug, Clone)]
struct CachedCargoNshm {
    stamp: Vec<(PathBuf, Option<SystemTime>)>,
    packages: Vec<CargoNshmPackage>,
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Returns the directory containing the enclosing `Cargo.lock` for `manifest_dir` (either
/// `manifest_dir` itself or its enclosing Cargo workspace root), if a lockfile already exists.
///
/// Running `cargo metadata --offline --locked` from the directory that owns `Cargo.lock` ensures
/// Cargo loads that workspace's `.cargo/config.toml` (not a member/preview subdirectory's extra
/// `[patch]` overrides) and never silently mutates the repository's tracked `Cargo.lock`.
fn workspace_cargo_lock_dir(manifest_dir: &Path) -> Option<PathBuf> {
    if manifest_dir.join("Cargo.lock").is_file() {
        return Some(manifest_dir.to_path_buf());
    }
    if std::fs::read_to_string(manifest_dir.join("Cargo.toml"))
        .is_ok_and(|text| text.contains("[workspace]"))
    {
        return None;
    }
    for ancestor in manifest_dir.ancestors().skip(1) {
        let cargo_toml = ancestor.join("Cargo.toml");
        if !cargo_toml.is_file() {
            continue;
        }
        if ancestor.join("Cargo.lock").is_file() {
            return Some(ancestor.to_path_buf());
        }
        if std::fs::read_to_string(&cargo_toml).is_ok_and(|text| text.contains("[workspace]")) {
            return None;
        }
    }
    None
}

fn cargo_roots(app: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            return;
        }
        let canon = dunce::canonicalize(&dir).unwrap_or(dir);
        if !roots.contains(&canon) {
            roots.push(canon);
        }
    };
    if let Ok(text) = crate::app_dir::read(&app.join("nsh.json"))
        && let Ok(config) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(rust) = config.get("rust")
    {
        match rust {
            serde_json::Value::String(rel) => push_unique(app.join(rel)),
            serde_json::Value::Array(items) => {
                for item in items {
                    if let Some(rel) = item.as_str() {
                        push_unique(app.join(rel));
                    }
                }
            }
            _ => {}
        }
    }
    if let Ok(text) = std::fs::read_to_string(app.join(LOCK))
        && let Ok(lock) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(packages) = lock.get("packages").and_then(|p| p.as_array())
    {
        for package in packages {
            // A package in nsh.lock without a native `"module"` (a TSX-only or
            // pure-asset nshm, even if published as a carrier crate with a
            // Cargo.toml) is never compiled by Cargo.
            if package["module"].as_str().is_none() {
                continue;
            }
            let dir = match (package["path"].as_str(), package["dir"].as_str()) {
                (Some(path), _) => Some(app.join(path)),
                (None, Some(dir)) => installed_dir().map(|h| h.join(dir)),
                (None, None) => None,
            };
            if let Some(dir) = dir {
                push_unique(dir);
            }
        }
    }
    roots
}

fn cargo_nshm_packages(app: &Path) -> Result<Vec<CargoNshmPackage>, String> {
    let roots = cargo_roots(app);
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    let key = dunce::canonicalize(app).unwrap_or_else(|_| app.to_path_buf());
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedCargoNshm>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.get(&key)
        && entry
            .stamp
            .iter()
            .all(|(path, mtime)| file_mtime(path) == *mtime)
    {
        return Ok(entry.packages.clone());
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut stamp_paths = BTreeSet::new();
    stamp_paths.insert(app.join("nsh.json"));
    stamp_paths.insert(app.join(LOCK));

    let mut found: Vec<(String, CargoNshmPackage)> = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for root_dir in &roots {
        let manifest = root_dir.join("Cargo.toml");
        stamp_paths.insert(manifest.clone());
        // Run from the directory owning `Cargo.lock` (falling back to `root_dir` when no lockfile
        // exists yet) so Cargo loads the workspace's own `.cargo/config.toml` rather than a
        // member or preview subdirectory's extra `[patch]` overrides, and pass `--locked` whenever
        // a lockfile exists so read-only bundling never mutates a repository's `Cargo.lock`.
        // If a member crate's `.cargo/config.toml` previously updated the shared workspace
        // `Cargo.lock` with member-scoped `[[patch.unused]]` entries, retrying `--locked` from
        // `root_dir` succeeds without mutating `Cargo.lock` either.
        let lock_dir = workspace_cargo_lock_dir(root_dir);
        let run_metadata = |cwd: &Path, locked: bool| {
            let mut cmd = Command::new(&cargo);
            cmd.current_dir(cwd)
                .args(["metadata", "--format-version", "1", "--offline"]);
            if locked {
                cmd.arg("--locked");
            }
            cmd.arg("--manifest-path").arg(&manifest).output()
        };
        let run_dir = lock_dir.as_deref().unwrap_or(root_dir);
        let mut output = match run_metadata(run_dir, lock_dir.is_some()) {
            Ok(out) => out,
            Err(_) => continue,
        };
        if !output.status.success()
            && lock_dir.is_some()
            && run_dir != root_dir
            && let Ok(retry) = run_metadata(root_dir, true)
            && retry.status.success()
        {
            output = retry;
        }
        if !output.status.success() {
            log::debug!(
                target: "nsh::nshm",
                "skipping Cargo nshm discovery for {}: {}",
                manifest.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
            continue;
        }
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            continue;
        };
        if let Some(ws_root) = metadata["workspace_root"].as_str() {
            stamp_paths.insert(Path::new(ws_root).join("Cargo.lock"));
            stamp_paths.insert(Path::new(ws_root).join("Cargo.toml"));
        }
        let Some(packages) = metadata["packages"].as_array() else {
            continue;
        };
        let Some(nodes) = metadata["resolve"]["nodes"].as_array() else {
            continue;
        };
        let canon_manifest = dunce::canonicalize(&manifest).unwrap_or(manifest.clone());
        let Some(root_pkg) = packages.iter().find(|p| {
            p["manifest_path"]
                .as_str()
                .and_then(|m| dunce::canonicalize(m).ok())
                .is_some_and(|m| m == canon_manifest)
        }) else {
            continue;
        };
        let Some(root_id) = root_pkg["id"].as_str() else {
            continue;
        };

        // BFS normal dependencies (not dev or build dependencies).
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
                if let Some(pkg_id) = dep["pkg"].as_str()
                    && normal
                    && !reached.contains(&pkg_id)
                {
                    reached.push(pkg_id);
                }
            }
        }

        for id in &reached[1..] {
            if !seen_ids.insert((*id).to_owned()) {
                continue;
            }
            let Some(p) = packages.iter().find(|p| p["id"] == *id) else {
                continue;
            };
            let Some(manifest_str) = p["manifest_path"].as_str() else {
                continue;
            };
            let Some(pkg_dir) = Path::new(manifest_str).parent() else {
                continue;
            };
            let nsh_json = pkg_dir.join("nsh.json");
            if !nsh_json.is_file() {
                continue;
            }
            stamp_paths.insert(nsh_json.clone());
            let pkg_dir = dunce::canonicalize(pkg_dir).unwrap_or_else(|_| pkg_dir.to_path_buf());
            let name = p["name"].as_str().unwrap_or_default().to_owned();
            let text = std::fs::read_to_string(&nsh_json)
                .map_err(|e| format!("{name}: cannot read {}: {e}", nsh_json.display()))?;
            let config: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| format!("{name}: nsh.json is not JSON: {e}"))?;
            let is_nshm = config.get("exports").is_some()
                || config.get("tokens").is_some()
                || config.get("sideEffects").is_some();
            if !is_nshm {
                continue;
            }

            let mut pkg_exports = BTreeMap::new();
            if let Some(exports_val) = config.get("exports") {
                let Some(map) = exports_val.as_object() else {
                    return Err(format!("{name}: nsh.json: \"exports\" must be an object"));
                };
                for (specifier, file_val) in map {
                    let Some(file) = file_val.as_str() else {
                        return Err(format!(
                            "{name}: nsh.json: exports: {specifier} is not a path"
                        ));
                    };
                    if file.is_empty()
                        || Path::new(file).is_absolute()
                        || file.split(['/', '\\']).any(|seg| seg == "..")
                    {
                        return Err(format!(
                            "{name}: nsh.json: exports: {file:?} is not a relative file inside the nshm"
                        ));
                    }
                    let path = pkg_dir.join(file);
                    if !path.is_file() {
                        return Err(format!(
                            "{name}: nsh.json: exports: {specifier}: no file {file}"
                        ));
                    }
                    pkg_exports.insert(specifier.clone(), path);
                }
            }

            let pkg_tokens = match config.get("tokens") {
                None => None,
                Some(v) => {
                    let Some(file) = v.as_str() else {
                        return Err(format!("{name}: nsh.json: \"tokens\" must be a path"));
                    };
                    if file.is_empty()
                        || Path::new(file).is_absolute()
                        || file.split(['/', '\\']).any(|seg| seg == "..")
                    {
                        return Err(format!(
                            "{name}: nsh.json: tokens: {file:?} is not a relative file inside the nshm"
                        ));
                    }
                    let path = pkg_dir.join(file);
                    if !path.is_file() {
                        return Err(format!("{name}: nsh.json: tokens: no file {file}"));
                    }
                    Some(path)
                }
            };

            let pkg_side_effects = match config.get("sideEffects") {
                None => None,
                Some(v) => Some(SideEffects::parse(v, &format!("{name}: nsh.json"))?),
            };

            if !pkg_exports.is_empty() || pkg_tokens.is_some() || pkg_side_effects.is_some() {
                found.push((
                    (*id).to_owned(),
                    CargoNshmPackage {
                        name,
                        dir: pkg_dir,
                        exports: pkg_exports,
                        tokens: pkg_tokens,
                        side_effects: pkg_side_effects,
                    },
                ));
            }
        }
    }

    found.sort_by(|(a_id, a), (b_id, b)| (&a.name, a_id).cmp(&(&b.name, b_id)));
    let packages: Vec<CargoNshmPackage> = found.into_iter().map(|(_, p)| p).collect();
    let stamp: Vec<(PathBuf, Option<SystemTime>)> = stamp_paths
        .into_iter()
        .map(|p| {
            let m = file_mtime(&p);
            (p, m)
        })
        .collect();
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            key,
            CachedCargoNshm {
                stamp,
                packages: packages.clone(),
            },
        );
    }
    Ok(packages)
}

/// Exported names discovered from a TSX/TS/JS nshm entry file (following
/// relative `export * from "./..."` re-exports).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TsxExports {
    /// Named runtime value exports (functions, consts, classes, enums, value re-exports).
    pub values: BTreeSet<String>,
    /// All named exports including type-only (`export type`, `export interface`).
    pub all: BTreeSet<String>,
    /// Whether the entry exports a `default` export.
    pub has_default: bool,
}

/// Scans `entry` (and any relative `export * from "./..."` re-exports) with
/// `oxc` to determine which symbols a TSX nshm exports, so hybrid native+TSX
/// modules avoid re-exporting or re-declaring shadowed native symbols.
pub fn tsx_exports(entry: &Path) -> TsxExports {
    let mut out = TsxExports::default();
    let mut visited = BTreeSet::new();
    collect_tsx_exports(entry, &mut visited, &mut out);
    out
}

fn collect_tsx_exports(file: &Path, visited: &mut BTreeSet<PathBuf>, out: &mut TsxExports) {
    use oxc::{
        allocator::Allocator,
        ast::ast::{BindingPattern, Declaration, Statement},
        parser::Parser,
        span::SourceType,
    };

    fn collect_binding(
        pat: &BindingPattern<'_>,
        values: &mut BTreeSet<String>,
        all: &mut BTreeSet<String>,
    ) {
        match pat {
            BindingPattern::BindingIdentifier(id) => {
                let name = id.name.to_string();
                values.insert(name.clone());
                all.insert(name);
            }
            BindingPattern::ObjectPattern(obj) => {
                for prop in &obj.properties {
                    collect_binding(&prop.value, values, all);
                }
                if let Some(rest) = &obj.rest {
                    collect_binding(&rest.argument, values, all);
                }
            }
            BindingPattern::ArrayPattern(arr) => {
                for elem in arr.elements.iter().flatten() {
                    collect_binding(elem, values, all);
                }
                if let Some(rest) = &arr.rest {
                    collect_binding(&rest.argument, values, all);
                }
            }
            BindingPattern::AssignmentPattern(assign) => collect_binding(&assign.left, values, all),
        }
    }

    let canon = dunce::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    if !visited.insert(canon.clone()) {
        return;
    }
    let Ok(source) = std::fs::read_to_string(&canon) else {
        return;
    };
    let source_type = SourceType::from_path(&canon).unwrap_or_else(|_| SourceType::tsx());
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, source_type).parse();
    for stmt in &parsed.program.body {
        match stmt {
            Statement::ExportDeclaration(export) => match &export.declaration {
                Declaration::VariableDeclaration(vars) => {
                    for d in &vars.declarations {
                        collect_binding(&d.id, &mut out.values, &mut out.all);
                    }
                }
                Declaration::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        let name = id.name.to_string();
                        out.values.insert(name.clone());
                        out.all.insert(name);
                    }
                }
                Declaration::ClassDeclaration(c) => {
                    if let Some(id) = &c.id {
                        let name = id.name.to_string();
                        out.values.insert(name.clone());
                        out.all.insert(name);
                    }
                }
                Declaration::TSEnumDeclaration(e) => {
                    let name = e.id.name.to_string();
                    out.values.insert(name.clone());
                    out.all.insert(name);
                }
                Declaration::TSTypeAliasDeclaration(t) => {
                    out.all.insert(t.id.name.to_string());
                }
                Declaration::TSInterfaceDeclaration(i) => {
                    out.all.insert(i.id.name.to_string());
                }
                Declaration::TSNamespaceDeclaration(ns) => {
                    let name = ns.id.name.to_string();
                    out.values.insert(name.clone());
                    out.all.insert(name);
                }
                _ => {}
            },
            Statement::ExportNamedDeclaration(export) => {
                let is_type_decl = export.export_kind.is_type();
                for spec in &export.specifiers {
                    let name = spec.exported.name().to_string();
                    if name == "default" {
                        out.has_default = true;
                        out.all.insert(name);
                        continue;
                    }
                    if !is_type_decl && !spec.export_kind.is_type() {
                        out.values.insert(name.clone());
                    }
                    out.all.insert(name);
                }
            }
            Statement::ExportFromDeclaration(export) => {
                let is_type_decl = export.export_kind.is_type();
                for spec in &export.specifiers {
                    let name = spec.exported.name().to_string();
                    if name == "default" {
                        out.has_default = true;
                        out.all.insert(name);
                        continue;
                    }
                    if !is_type_decl && !spec.export_kind.is_type() {
                        out.values.insert(name.clone());
                    }
                    out.all.insert(name);
                }
            }
            Statement::ExportDefaultDeclaration(_) => {
                out.has_default = true;
                out.all.insert("default".to_owned());
            }
            Statement::ExportAllDeclaration(all_decl) => {
                if let Some(exported) = &all_decl.exported {
                    let name = exported.name().to_string();
                    if !all_decl.export_kind.is_type() {
                        out.values.insert(name.clone());
                    }
                    out.all.insert(name);
                } else {
                    let spec = all_decl.source.value.as_str();
                    if (spec.starts_with("./") || spec.starts_with("../"))
                        && let Some(parent) = canon.parent()
                        && let Some(target) = resolve_relative_ts(parent, spec)
                    {
                        collect_tsx_exports(&target, visited, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn resolve_relative_ts(base_dir: &Path, spec: &str) -> Option<PathBuf> {
    let raw = base_dir.join(spec);
    if raw.is_file() {
        return Some(raw);
    }
    for ext in ["tsx", "ts", "jsx", "js", "mts", "mjs"] {
        let mut candidate = raw.as_os_str().to_os_string();
        candidate.push(".");
        candidate.push(ext);
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    if raw.is_dir() {
        for index in ["index.tsx", "index.ts", "index.jsx", "index.js"] {
            let p = raw.join(index);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_are_read_from_the_lock() {
        let app = std::env::temp_dir().join(format!("nsh-nshm-exports-{}", std::process::id()));
        let ui = std::env::temp_dir().join("nsh-nshm-exports-ui");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(ui.join("src")).unwrap();
        std::fs::create_dir_all(ui.join("assets/themes")).unwrap();
        std::fs::write(ui.join("src/index.tsx"), "export const x = 1;").unwrap();
        std::fs::write(ui.join("assets/themes/tokens.json"), r#"{}"#).unwrap();
        assert!(exports(&app).unwrap().is_empty());
        assert!(tokens(&app).unwrap().is_empty());
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "acme-ui", "path": "../nsh-nshm-exports-ui", "exports": { "acme-ui": "src/index.tsx" }, "tokens": "assets/themes/tokens.json" },
                { "name": "acme-gauge", "path": "../nsh-nshm-exports-ui", "module": "acme-gauge" }
            ] }"#,
        )
        .unwrap();
        let found = exports(&app).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "acme-ui");
        assert!(found[0].1.ends_with("src/index.tsx"));
        let found_tokens = tokens(&app).unwrap();
        assert_eq!(found_tokens.len(), 1);
        assert_eq!(found_tokens[0].0, "acme-ui");
        assert!(found_tokens[0].1.ends_with("assets/themes/tokens.json"));
        assert_eq!(
            modules(&app).unwrap(),
            [("acme-gauge".to_owned(), "acme-gauge".to_owned())]
        );
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "acme-ui", "path": "../nsh-nshm-exports-ui", "exports": { "acme-ui": "src/missing.tsx" } }
            ] }"#,
        )
        .unwrap();
        assert!(exports(&app).unwrap_err().contains("not installed"));
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "acme-ui", "path": "../nsh-nshm-exports-ui", "tokens": "tokens/missing.theme.json" }
            ] }"#,
        )
        .unwrap();
        assert!(tokens(&app).unwrap_err().contains("not installed"));
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "acme-ui", "path": "../nsh-nshm-exports-ui", "tokens": "../escape.theme.json" }
            ] }"#,
        )
        .unwrap();
        assert!(tokens(&app).unwrap_err().contains("not a relative file"));
        std::fs::remove_dir_all(&app).unwrap();
        std::fs::remove_dir_all(&ui).unwrap();
    }

    #[test]
    fn side_effects_are_read_from_lock_and_manifest_and_match_globs() {
        let app =
            std::env::temp_dir().join(format!("nsh-nshm-side-effects-{}", std::process::id()));
        let ui = std::env::temp_dir().join(format!("nsh-nshm-se-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&app);
        let _ = std::fs::remove_dir_all(&ui);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&ui).unwrap();

        // Read directly from `nsh.lock`.
        std::fs::write(
            app.join(LOCK),
            format!(
                r#"{{ "version": 2, "packages": [
                    {{ "name": "acme-ui", "path": "../nsh-nshm-se-ui-{}", "sideEffects": false }}
                ] }}"#,
                std::process::id()
            ),
        )
        .unwrap();
        let found = side_effects(&app).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, SideEffects::Bool(false));

        // Fallback to `<dir>/nsh.json` when the lock entry omits `sideEffects`.
        std::fs::write(
            app.join(LOCK),
            format!(
                r#"{{ "version": 2, "packages": [
                    {{ "name": "acme-ui", "path": "../nsh-nshm-se-ui-{}" }}
                ] }}"#,
                std::process::id()
            ),
        )
        .unwrap();
        std::fs::write(
            ui.join("nsh.json"),
            r#"{ "name": "acme-ui", "version": "1.0.0", "exports": { "acme-ui": "src/index.tsx" }, "sideEffects": ["./src/init.ts", "*.css"] }"#,
        )
        .unwrap();
        let found = side_effects(&app).unwrap();
        assert_eq!(found.len(), 1);
        let se = &found[0].1;
        assert_eq!(se.matches_relative("src/init.ts"), Some(true));
        assert_eq!(se.matches_relative("src/theme/base.css"), Some(true));
        assert_eq!(se.matches_relative("src/Button.tsx"), Some(false));

        // Invalid path escape rejected.
        assert!(
            SideEffects::parse(&serde_json::json!(["../escape.ts"]), "test")
                .unwrap_err()
                .contains("not a relative path")
        );
        assert!(
            SideEffects::parse(&serde_json::json!(123), "test")
                .unwrap_err()
                .contains("boolean or an array")
        );

        let _ = std::fs::remove_dir_all(&app);
        let _ = std::fs::remove_dir_all(&ui);
    }

    #[test]
    fn pure_asset_nshm_assets_are_read_from_lock_and_fallback() {
        let root =
            std::env::temp_dir().join(format!("nsh-nshm-pure-assets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("app");
        let pkg = root.join("tinto-theme");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(pkg.join("assets/themes/tinto/bindings")).unwrap();
        std::fs::write(
            pkg.join("assets/assets.toml"),
            "[[asset]]\npath = \"themes/tinto/**/*.json\"\n",
        )
        .unwrap();
        std::fs::write(pkg.join("assets/themes/tinto/tinto.resolver.json"), "{}").unwrap();
        std::fs::write(
            pkg.join("assets/themes/tinto/bindings/tinto.components.tokens.json"),
            "{}",
        )
        .unwrap();
        std::fs::write(pkg.join("assets/.DS_Store"), "ignore").unwrap();

        // Explicit `"assets"` in `nsh.lock`.
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "tinto-theme", "version": "0.13.1", "path": "../tinto-theme", "assets": "assets" }
            ] }"#,
        )
        .unwrap();
        let found = assets(&app).unwrap();
        let paths: Vec<&str> = found.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "@tinto-theme/assets.toml",
                "@tinto-theme/themes/tinto/bindings/tinto.components.tokens.json",
                "@tinto-theme/themes/tinto/tinto.resolver.json",
            ]
        );

        // Fallback to implicit `assets/assets.toml` when lock omits `"assets"` and no Cargo.toml exists.
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "tinto-theme", "version": "0.13.1", "path": "../tinto-theme" }
            ] }"#,
        )
        .unwrap();
        let implicit = assets(&app).unwrap();
        assert_eq!(implicit.len(), 3);

        // Path traversal rejected.
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "tinto-theme", "version": "0.13.1", "path": "../tinto-theme", "assets": "../escape" }
            ] }"#,
        )
        .unwrap();
        assert!(
            assets(&app)
                .unwrap_err()
                .contains("not a relative directory")
        );

        // Missing directory rejected.
        std::fs::write(
            app.join(LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "tinto-theme", "version": "0.13.1", "path": "../tinto-theme", "assets": "no-such-dir" }
            ] }"#,
        )
        .unwrap();
        assert!(assets(&app).unwrap_err().contains("not installed"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
