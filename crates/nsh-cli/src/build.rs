use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Context as _;
use nsh_bundler::{AppInfo, BundleError, BundleOptions};
use nsh_core::element::{
    AssetFilterManifest, BuildContext, ResolvedAsset, asset_context, resolve_package_assets,
};

use crate::ui;

/// A failed build, formatted for terminals and for device error screens.
#[derive(Debug)]
pub(crate) struct BuildError {
    pub(crate) colored: String,
    pub(crate) plain: String,
}

impl BuildError {
    /// A build that failed before bundling (a manifest it cannot read).
    pub(crate) fn other(err: anyhow::Error) -> Self {
        let message = format!("{err:#}");
        Self {
            colored: message.clone(),
            plain: message,
        }
    }
}

impl From<BundleError> for BuildError {
    fn from(err: BundleError) -> Self {
        Self {
            colored: err.colored,
            plain: err.plain,
        }
    }
}

impl From<nsh_js::JsError> for BuildError {
    fn from(err: nsh_js::JsError) -> Self {
        Self {
            colored: err.message.clone(),
            plain: err.message,
        }
    }
}

/// A compiled app, in memory.
pub(crate) struct Built {
    /// The bundle as JS source.
    pub(crate) code: String,
    /// The bundle as QuickJS bytecode.
    pub(crate) bytecode: Vec<u8>,
    /// Source map of `code`.
    pub(crate) source_map: Option<String>,
    /// Shared and lazy chunks for a split build ([`compile_split`]).
    pub(crate) chunks: Vec<BuiltChunk>,
    /// Static chunks required by the entry, including transitive imports.
    pub(crate) entry_imports: Vec<String>,
    /// The files the app ships: those it imports and those its UI sets'
    /// crates ship ([`crate_assets`]).
    pub(crate) assets: Vec<Asset>,
    /// The directory its imported assets are named from
    /// (`nsh_bundler::Bundle::asset_root`), where the dev server finds the
    /// media files a literal `asset:/` URL names; `None` for a Rust app.
    pub(crate) asset_root: Option<PathBuf>,
    /// Files of the last build, including shared sources outside the app.
    pub(crate) watch_files: Vec<PathBuf>,
    /// The directories outside the app its `import.meta.glob` patterns
    /// search (`nsh_bundler::Bundle::glob_dirs`).
    pub(crate) glob_dirs: Vec<nsh_bundler::GlobDir>,
    /// Every `import.meta.glob` pattern it searched, in the app or outside
    /// it (`nsh_bundler::Bundle::glob_patterns`).
    pub(crate) glob_patterns: Vec<nsh_bundler::GlobDir>,
    /// What the app declares it may reach (`nsh.json` `capabilities`).
    pub(crate) capabilities: Option<nsh_core::access::Capabilities>,
    /// Checked URL claims, including fileTypes-derived claims, from the bundler.
    pub(crate) url_schemes: Vec<String>,
    /// The UI sets it imports, by specifier ([`imported_sets`]).
    pub(crate) ui_sets: Vec<String>,
    /// What its code uses of the native modules, by export
    /// (`nsh_bundler::Bundle::native_use`); `None` when unknown (a Rust
    /// app's, a development build's).
    pub(crate) native_use: Option<nsh_bundler::NativeUse>,
    /// What the entry chunk's own code uses of them
    /// (`nsh_bundler::Bundle::entry_native_use`); `None` when unknown, and
    /// then the chunks' are not used either: everything is the entry's.
    pub(crate) entry_native_use: Option<nsh_bundler::NativeUse>,
    /// How long bundling and compiling took (a development build's: bundling, [`compile_hot`]).
    pub(crate) elapsed: Duration,
    /// A Rust app (`nsh.json` `"root"`, [`rust_root`]): no bundle, its
    /// runners mount its root.
    pub(crate) rust_root: bool,
}

/// What a Rust app (`nsh.json` `"root"`) ships besides its runner: the
/// files its crates and locked `nshm` asset packages register (no bundle: the
/// runner mounts the root).
pub(crate) fn rust_root_for(entry: &Path) -> anyhow::Result<Built> {
    let app_dir = crate::entry::app_dir(entry);
    Ok(Built {
        assets: package_assets(&app_dir)?,
        ..rust_root()
    })
}

/// What a Rust app (`nsh.json` `"root"`) ships besides its runner: the
/// files its crates register (no bundle: the runner mounts the root).
pub(crate) fn rust_root() -> Built {
    Built {
        code: String::new(),
        bytecode: Vec::new(),
        source_map: None,
        chunks: Vec::new(),
        entry_imports: Vec::new(),
        assets: sort_assets(crate_assets()),
        asset_root: None,
        watch_files: Vec::new(),
        glob_dirs: Vec::new(),
        glob_patterns: Vec::new(),
        capabilities: None,
        url_schemes: Vec::new(),
        ui_sets: Vec::new(),
        native_use: None,
        entry_native_use: None,
        elapsed: Duration::ZERO,
        rust_root: true,
    }
}

/// A chunk of a split build: app code `import()` loads on demand.
pub(crate) struct BuiltChunk {
    /// Its id (`Screen.js`): the name the app's code imports it by, stable
    /// while the app's modules keep their names. Packagers map it to the
    /// chunk's file or URL.
    pub(crate) id: String,
    /// The chunk as JS source (an ES module).
    pub(crate) code: String,
    /// The chunk as QuickJS bytecode.
    pub(crate) bytecode: Vec<u8>,
    /// Source map of `code`.
    pub(crate) source_map: Option<String>,
    /// What its own code uses of the native modules
    /// (`nsh_bundler::Bundle::chunk_native_use`); `None` when unknown.
    pub(crate) native_use: Option<nsh_bundler::NativeUse>,
}

/// A file an app ships.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asset {
    /// Its path among the app's assets (`asset:/<path>`), `/`-separated.
    pub(crate) path: String,
    /// The file.
    pub(crate) source: PathBuf,
    /// The targets it is for; none: every target
    /// (`Registry::assets_for`).
    pub(crate) targets: Vec<nsh_core::platform::Os>,
    /// Whether this asset comes from a non-Rust `nshm` package (not compiled
    /// into `Registry::assets` / `served_asset_files()`), so its emitted
    /// `assets.toml` expands globs into concrete entries for runtime discovery.
    pub(crate) from_nshm: bool,
}

/// The files the UI sets' crates ship (`Registry::assets`), published
/// under `@<package>/`.
pub(crate) fn crate_assets() -> impl Iterator<Item = Asset> {
    let assets: Vec<Asset> = crate::ui_sets()
        .iter()
        .flat_map(|set| &set.assets)
        .map(|file| Asset {
            path: file.path.clone(),
            source: PathBuf::from(&file.source),
            targets: file.targets.clone(),
            from_nshm: false,
        })
        .collect();
    assets.into_iter()
}

/// The files locked `nshm` asset packages in `app_dir` ship (`nsh.json`
/// `"assets"` or implicit `assets/assets.toml`), published under `@<package>/`.
pub(crate) fn nshm_assets(app_dir: &Path) -> anyhow::Result<Vec<Asset>> {
    let files = nsh_bundler::nshm::assets(app_dir).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(files
        .into_iter()
        .map(|file| Asset {
            path: file.path,
            source: file.source,
            targets: Vec::new(),
            from_nshm: true,
        })
        .collect())
}

/// All package-scoped assets for the app in `app_dir`: UI sets' crates
/// ([`crate_assets`]) plus locked `nshm` asset packages ([`nshm_assets`]),
/// deduplicated with Rust UI-set crate entries taking precedence.
pub(crate) fn package_assets(app_dir: &Path) -> anyhow::Result<Vec<Asset>> {
    Ok(sort_assets(crate_assets().chain(nshm_assets(app_dir)?)))
}

/// The files the UI sets' crates ship for `target`
/// (`Registry::assets`, `Registry::assets_for`).
pub(crate) fn crate_assets_for(target: nsh_core::platform::Os) -> Vec<Asset> {
    rust_root().assets_for(Some(target)).cloned().collect()
}

fn sort_assets(assets: impl IntoIterator<Item = Asset>) -> Vec<Asset> {
    let mut assets: Vec<Asset> = assets.into_iter().collect();
    assets.sort_by(|a, b| a.path.cmp(&b.path));
    assets.dedup_by(|a, b| a.path == b.path && a.targets == b.targets);
    assets
}

/// The native modules of `natives` that are UI sets (`nsh/base`, an
/// app's own): what a host must serve besides nsh's own modules, which
/// every host has.
fn imported_sets(natives: &[String]) -> Vec<String> {
    natives
        .iter()
        .filter(|spec| crate::ui_sets().iter().any(|set| set.specifier == **spec))
        .cloned()
        .collect()
}

/// The app's assets: `imported` (relative to the app's directory `root`,
/// the bundle's `asset_root`), the UI sets' ([`crate_assets`]), and locked
/// `nshm` asset packages ([`nshm_assets`]).
fn assets(root: &Path, imported: &[PathBuf]) -> anyhow::Result<Vec<Asset>> {
    Ok(sort_assets(
        imported
            .iter()
            .map(|rel| Asset {
                path: rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
                source: root.join(rel),
                targets: Vec::new(),
                from_nshm: false,
            })
            .chain(crate_assets())
            .chain(nshm_assets(root)?),
    ))
}

/// A file to ship in a packaged app or serve from the dev server: either
/// copied from disk or generated in memory (such as a pruned `assets.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PackagedAssetContent {
    /// Physical file on disk.
    File(PathBuf),
    /// Generated bytes (for example a pruned `assets.toml` manifest).
    Bytes(Vec<u8>),
}

/// One resolved asset ready to be written into a build output or package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackagedAsset {
    /// Resolved logical path among the app's assets (`asset:/<path>`),
    /// `/`-separated.
    pub(crate) path: String,
    /// File source or generated bytes.
    pub(crate) content: PackagedAssetContent,
}

impl PackagedAsset {
    /// Writes this asset into `assets_dir/<path>`, creating parent directories.
    pub(crate) fn write_to(&self, assets_dir: &Path) -> anyhow::Result<()> {
        let dest = assets_dir.join(&self.path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        match &self.content {
            PackagedAssetContent::File(source) => {
                fs::copy(source, &dest).with_context(|| format!("copy {}", self.path))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&dest)?.permissions().mode();
                    if mode & 0o200 == 0 {
                        fs::set_permissions(&dest, fs::Permissions::from_mode(mode | 0o200))?;
                    }
                }
            }
            PackagedAssetContent::Bytes(bytes) => {
                fs::write(&dest, bytes).with_context(|| format!("write {}", self.path))?;
            }
        }
        Ok(())
    }

    /// Returns the bytes of this asset (reading from disk or cloning memory).
    pub(crate) fn read_bytes(&self) -> anyhow::Result<Vec<u8>> {
        match &self.content {
            PackagedAssetContent::File(source) => {
                fs::read(source).with_context(|| format!("read {}", self.path))
            }
            PackagedAssetContent::Bytes(bytes) => Ok(bytes.clone()),
        }
    }
}

/// Splits `@<package>/<rel>` into `(<package>, <rel>)`.
fn split_package_asset_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix('@')?;
    let (pkg, rel) = rest.split_once('/')?;
    (!pkg.is_empty() && !rel.is_empty()).then_some((pkg, rel))
}

/// Filters and alias-resolves `assets` for `ctx`, emitting pruned `assets.toml`
/// manifests for packages that declare one (and expanding globs into concrete
/// paths for non-Rust `nshm` asset packages so runtime `AssetService` catalogs
/// every file without `served_asset_files()`).
pub(crate) fn resolve_assets_for_context(
    assets: &[Asset],
    ctx: &BuildContext,
) -> anyhow::Result<Vec<PackagedAsset>> {
    let target = ctx.target_os();
    let mut by_package: BTreeMap<String, BTreeMap<String, PathBuf>> = BTreeMap::new();
    let mut pkg_all_nshm: BTreeMap<String, bool> = BTreeMap::new();
    let mut out: Vec<PackagedAsset> = Vec::new();

    for asset in assets {
        if !asset.targets.is_empty() && target.is_some_and(|t| !asset.targets.contains(&t)) {
            continue;
        }
        if let Some((pkg, rel)) = split_package_asset_path(&asset.path) {
            by_package
                .entry(pkg.to_owned())
                .or_default()
                .insert(rel.to_owned(), asset.source.clone());
            pkg_all_nshm
                .entry(pkg.to_owned())
                .and_modify(|all| *all &= asset.from_nshm)
                .or_insert(asset.from_nshm);
        } else {
            out.push(PackagedAsset {
                path: asset.path.clone(),
                content: PackagedAssetContent::File(asset.source.clone()),
            });
        }
    }

    for (pkg, pkg_files) in by_package {
        let expand_for_nshm = pkg_all_nshm.get(&pkg).copied().unwrap_or(false);
        let manifest = match pkg_files.get("assets.toml") {
            Some(source) => match fs::read_to_string(source) {
                Ok(text) => Some(
                    AssetFilterManifest::parse(&text)
                        .with_context(|| format!("parse @{pkg}/assets.toml"))?,
                ),
                Err(_) => None,
            },
            None => None,
        };

        if let Some(manifest) = manifest {
            let rel_list: Vec<String> = pkg_files.keys().cloned().collect();
            let resolved = resolve_package_assets(&pkg, &rel_list, &manifest, ctx)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            for item in &resolved.included {
                if let Some(source) = pkg_files.get(&item.physical_path) {
                    out.push(PackagedAsset {
                        path: format!("@{pkg}/{}", item.logical_path),
                        content: PackagedAssetContent::File(source.clone()),
                    });
                }
            }
            let manifest_toml = if expand_for_nshm {
                expand_manifest_for_nshm(&resolved.pruned_manifest, &resolved.included)
            } else {
                resolved.pruned_manifest
            };
            out.push(PackagedAsset {
                path: format!("@{pkg}/assets.toml"),
                content: PackagedAssetContent::Bytes(manifest_toml.into_bytes()),
            });
        } else {
            let concrete_paths: Vec<String> = pkg_files.keys().cloned().collect();
            for (rel, source) in pkg_files {
                out.push(PackagedAsset {
                    path: format!("@{pkg}/{rel}"),
                    content: PackagedAssetContent::File(source),
                });
            }
            if expand_for_nshm && !concrete_paths.is_empty() {
                let synthesized = format_files_toml(&concrete_paths);
                out.push(PackagedAsset {
                    path: format!("@{pkg}/assets.toml"),
                    content: PackagedAssetContent::Bytes(synthesized.into_bytes()),
                });
            }
        }
    }

    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    Ok(out)
}

fn format_files_toml(paths: &[String]) -> String {
    let mut out = String::from("files = [\n");
    for path in paths {
        if let Ok(quoted) = serde_json::to_string(path) {
            out.push_str("  ");
            out.push_str(&quoted);
            out.push_str(",\n");
        }
    }
    out.push_str("]\n");
    out
}

/// Expands glob rules in a pruned `assets.toml` into concrete per-file entries
/// for non-Rust `nshm` asset packages, preserving metadata (`kind`, `namespace`,
/// `tags`, etc.) and avoiding duplicate exact entries.
fn expand_manifest_for_nshm(pruned_toml: &str, included: &[ResolvedAsset]) -> String {
    let (top_level, raw_blocks) = split_manifest_sections(pruned_toml);
    let mut blocks: Vec<(nsh_core::element::AssetFilterEntry, String)> = Vec::new();
    for raw in raw_blocks {
        if let Ok(parsed) = AssetFilterManifest::parse(&raw)
            && let Some(entry) = parsed.entries.into_iter().next()
        {
            blocks.push((entry, raw));
        }
    }

    let mut concrete_blocks: Vec<String> = Vec::new();
    let mut unmatched_files: Vec<String> = Vec::new();

    for item in included {
        let mut matches: Vec<(usize, (u8, usize, usize))> = blocks
            .iter()
            .enumerate()
            .filter(|(_, (entry, _))| {
                entry.matches_path(&item.physical_path)
                    && entry.excluded_by(&item.physical_path).is_none()
            })
            .map(|(idx, (entry, _))| (idx, rule_specificity(&entry.path)))
            .collect();

        if matches.is_empty() {
            unmatched_files.push(item.logical_path.clone());
            continue;
        }
        matches.sort_by_key(|(idx, spec)| (*spec, *idx));
        let (winner_idx, _) = matches.last().copied().expect("non-empty matches");
        let (winner_entry, winner_raw) = &blocks[winner_idx];
        let rewritten = rewrite_asset_block(
            winner_raw,
            &winner_entry.path,
            &item.physical_path,
            &item.logical_path,
            item.alias.is_some(),
        );
        concrete_blocks.push(rewritten);
    }

    let mut parts: Vec<String> = Vec::new();
    let cleaned_top = strip_top_level_files(&top_level);
    if !cleaned_top.trim().is_empty() {
        parts.push(cleaned_top.trim().to_owned());
    }
    if !unmatched_files.is_empty() {
        parts.push(format_files_toml(&unmatched_files).trim_end().to_owned());
    }
    for block in concrete_blocks {
        let trimmed = block.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        let mut out = parts.join("\n\n");
        out.push('\n');
        out
    }
}

fn rule_specificity(path: &str) -> (u8, usize, usize) {
    let norm = asset_context::normalize_rel_path(path);
    if !asset_context::is_glob(&norm) {
        return (3, usize::MAX, norm.len());
    }
    let segments: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    let has_double_star = segments.contains(&"**");
    let literal_segments = segments
        .iter()
        .filter(|s| !asset_context::is_glob(s))
        .count();
    let tier = if has_double_star { 1 } else { 2 };
    (tier, literal_segments, norm.len())
}

fn split_manifest_sections(toml: &str) -> (String, Vec<String>) {
    let mut top = String::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_asset = false;

    for line in toml.split_inclusive('\n') {
        let trimmed = line.trim();
        let header = trimmed.split('#').next().unwrap_or("").trim();
        if header == "[[asset]]" {
            if !current.is_empty() {
                if in_asset {
                    blocks.push(std::mem::take(&mut current));
                } else {
                    top.push_str(&std::mem::take(&mut current));
                }
            }
            in_asset = true;
            current.push_str(line);
        } else if in_asset
            && header.starts_with('[')
            && !header.starts_with("[[")
            && header.ends_with(']')
            && header[1..header.len() - 1].trim().starts_with("asset.")
        {
            current.push_str(line);
        } else if header.starts_with('[') && header.ends_with(']') {
            if in_asset && !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
                in_asset = false;
            }
            current.push_str(line);
        } else {
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        if in_asset {
            blocks.push(current);
        } else {
            top.push_str(&current);
        }
    }
    (top, blocks)
}

fn bracket_delta(s: &str) -> i32 {
    let mut delta = 0i32;
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'"') => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if b == b'\'' {
                    quote = None;
                }
            }
            _ => match b {
                b'"' | b'\'' => quote = Some(b),
                b'#' => break,
                b'[' => delta += 1,
                b']' => delta -= 1,
                _ => {}
            },
        }
        i += 1;
    }
    delta
}

fn strip_top_level_files(top: &str) -> String {
    let mut out = String::new();
    let mut skip_depth = 0i32;
    for line in top.split_inclusive('\n') {
        if skip_depth > 0 {
            skip_depth += bracket_delta(line);
            continue;
        }
        if let Some((key, val)) = line.split_once('=')
            && key.trim() == "files"
        {
            skip_depth = bracket_delta(val).max(0);
            continue;
        }
        out.push_str(line);
    }
    out
}

fn capture_subdir(pattern: &str, physical_path: &str) -> String {
    let pat_norm = asset_context::normalize_rel_path(pattern);
    let pat_segs: Vec<&str> = pat_norm.split('/').filter(|s| !s.is_empty()).collect();
    let literal_prefix = pat_segs
        .iter()
        .take_while(|s| !asset_context::is_glob(s))
        .count();
    let file_norm = asset_context::normalize_rel_path(physical_path);
    let file_segs: Vec<&str> = file_norm.split('/').filter(|s| !s.is_empty()).collect();
    if file_segs.len() <= literal_prefix + 1 {
        return String::new();
    }
    file_segs[literal_prefix..file_segs.len() - 1].join("/")
}

fn rewrite_asset_block(
    raw: &str,
    pattern: &str,
    physical_path: &str,
    logical_path: &str,
    drop_alias: bool,
) -> String {
    let quoted_path =
        serde_json::to_string(logical_path).unwrap_or_else(|_| format!("{logical_path:?}"));
    let subdir = capture_subdir(pattern, physical_path);
    let mut out = String::new();
    let mut in_subtable = false;
    let mut skip_depth = 0i32;

    for line in raw.split_inclusive('\n') {
        if skip_depth > 0 {
            skip_depth += bracket_delta(line);
            continue;
        }
        let trimmed = line.trim();
        let header = trimmed.split('#').next().unwrap_or("").trim();
        if header.starts_with('[') && !header.starts_with("[[") && header.ends_with(']') {
            in_subtable = true;
        }
        if !in_subtable && let Some((key, val)) = line.split_once('=') {
            match key.trim() {
                "path" => {
                    out.push_str("path = ");
                    out.push_str(&quoted_path);
                    out.push('\n');
                    continue;
                }
                "exclude" => {
                    skip_depth = bracket_delta(val).max(0);
                    continue;
                }
                "alias" if drop_alias => {
                    continue;
                }
                "namespace" if line.contains("{subdir}") => {
                    let replaced = if subdir.is_empty() {
                        line.replace("/{subdir}", "")
                            .replace("{subdir}/", "")
                            .replace("{subdir}", "")
                    } else {
                        line.replace("{subdir}", &subdir)
                    };
                    out.push_str(&replaced);
                    continue;
                }
                _ => {}
            }
        }
        out.push_str(line);
    }
    out
}

impl Built {
    /// The files the package for `target` ships: the app's own, and the
    /// crates' of every target or of `target` ([`Registry::assets_for`]).
    /// No `target`: all of them.
    ///
    /// [`Registry::assets_for`]: nsh_core::element::Registry::assets_for
    #[allow(dead_code)]
    pub(crate) fn assets_for(
        &self,
        target: Option<nsh_core::platform::Os>,
    ) -> impl Iterator<Item = &Asset> {
        let mut seen = std::collections::HashSet::new();
        self.assets.iter().filter(move |asset| {
            (asset.targets.is_empty()
                || target.is_none_or(|target| asset.targets.contains(&target)))
                && seen.insert(asset.path.as_str())
        })
    }

    /// The files the package for `ctx` ships: target-scoped, `when`-filtered,
    /// alias-resolved, with pruned `assets.toml` manifests for packages that
    /// declare one.
    pub(crate) fn assets_for_context(
        &self,
        ctx: &BuildContext,
    ) -> anyhow::Result<Vec<PackagedAsset>> {
        resolve_assets_for_context(&self.assets, ctx)
    }

    /// `capabilities.json` (written next to the bundle), when the app
    /// declares capabilities.
    pub(crate) fn capabilities_json(&self) -> Option<String> {
        self.capabilities.as_ref().map(|c| c.to_json().to_string())
    }

    /// `(3.2 KB js<, 9.8 KB bytecode><, 2 chunks><more>, 21ms)`, dimmed.
    pub(crate) fn summary(&self, more: &str) -> String {
        summary(
            self.code.len(),
            self.bytecode.len(),
            self.chunks.len(),
            more,
            self.elapsed,
        )
    }
}

/// [`Built::summary`] of a build of `code` bytes of JS, `bytecode` bytes of
/// bytecode (0: none) and `chunks` chunks that took `elapsed`.
pub(crate) fn summary(
    code: usize,
    bytecode: usize,
    chunks: usize,
    more: &str,
    elapsed: Duration,
) -> String {
    let bytecode = if bytecode == 0 {
        String::new()
    } else {
        format!(", {} bytecode", ui::bytes(bytecode))
    };
    let chunks = match chunks {
        0 => String::new(),
        1 => ", 1 chunk".to_owned(),
        n => format!(", {n} chunks"),
    };
    ui::dim(format!(
        "({} js{bytecode}{chunks}{more}, {})",
        ui::bytes(code),
        ui::duration(elapsed)
    ))
}

impl BuildError {
    /// The error for a command that ends with it.
    pub(crate) fn into_error(self, entry: &Path) -> anyhow::Error {
        ui::failure(format!("building {} failed", ui::path(entry)), self.colored)
    }
}

/// Bundles `entry` and compiles it to bytecode: one bundle, holding what
/// `import()` loads too (native packages).
#[cfg(test)]
pub(crate) fn compile(entry: &Path, release: bool) -> Result<Built, BuildError> {
    compile_with_id(entry, release, None)
}

/// [`compile`] with a platform's ID for `appInfo()`.
#[cfg(test)]
pub(crate) fn compile_with_id(
    entry: &Path,
    release: bool,
    id: Option<&str>,
) -> Result<Built, BuildError> {
    compile_with_context(entry, release, false, id, None)
}

/// [`compile_with_id`] with an explicit [`BuildContext`]; `split`: with the
/// chunks `import()` loads beside the bundle.
pub(crate) fn compile_with_context(
    entry: &Path,
    release: bool,
    split: bool,
    id: Option<&str>,
    context: Option<&BuildContext>,
) -> Result<Built, BuildError> {
    let mut info = AppInfo::default();
    if let Some(id) = id {
        info.id = Some(id.to_owned());
    }
    compile_with(
        entry,
        release,
        split,
        false,
        release.into(),
        info,
        context,
        false,
    )
}

/// [`compile_with_id`] for `nsh test` host runs, where design-only modules
/// (`*.design.{ts,tsx}`, `*.meta.{ts,tsx}`) are permitted.
pub(crate) fn compile_with_id_for_test(
    entry: &Path,
    release: bool,
    id: Option<&str>,
) -> Result<Built, BuildError> {
    let mut info = AppInfo::default();
    if let Some(id) = id {
        info.id = Some(id.to_owned());
    }
    compile_with(
        entry,
        release,
        false,
        false,
        release.into(),
        info,
        None,
        true,
    )
}

/// [`compile`] in release mode for a package of `config`'s app (`split`:
/// as [`compile_split`] does, for web apps), giving it `config`'s version
/// and build number (`--version`, `--build`), with `context`. Web packages
/// execute JS source natively in the browser and skip unused QuickJS bytecode
/// compilation; native packages and `nsh build --split` keep it.
pub(crate) fn compile_package_with_context(
    entry: &Path,
    split: bool,
    config: &crate::package::AppConfig,
    context: &BuildContext,
) -> Result<Built, BuildError> {
    compile_with(
        entry,
        true,
        split,
        split,
        true.into(),
        app_info(entry, config),
        Some(context),
        false,
    )
}

/// [`compile_package_with_context`] without an explicit [`BuildContext`].
#[cfg(test)]
pub(crate) fn compile_package(
    entry: &Path,
    split: bool,
    config: &crate::package::AppConfig,
) -> Result<Built, BuildError> {
    compile_with(
        entry,
        true,
        split,
        split,
        true.into(),
        app_info(entry, config),
        None,
        false,
    )
}

/// [`compile`], with what `import()` loads split into chunks
/// ([`Built::chunks`]) loaded on demand (web apps).
#[cfg(test)]
pub(crate) fn compile_split(entry: &Path, release: bool) -> Result<Built, BuildError> {
    compile_with(
        entry,
        release,
        true,
        false,
        release.into(),
        AppInfo::default(),
        None,
        false,
    )
}

/// [`compile`] in release mode (minified), with the bytecode stripped as
/// `strip` says (signed packages keep their line tables by default), giving
/// the app `config`'s version and build number.
pub(crate) fn compile_release(
    entry: &Path,
    strip: nsh_js::Strip,
    config: &crate::package::AppConfig,
) -> Result<Built, BuildError> {
    compile_with(
        entry,
        true,
        false,
        false,
        strip,
        app_info(entry, config),
        None,
        false,
    )
}

/// What the app of `entry` uses of the native modules
/// (`nsh_bundler::Bundle::native_use`), from a release bundle that is not
/// compiled to bytecode: `nsh check` reads it.
pub(crate) fn native_use(entry: &Path) -> Result<nsh_bundler::NativeUse, BuildError> {
    let bundle = nsh_bundler::bundle(&BundleOptions {
        entry: entry.to_path_buf(),
        minify: false,
        development: false,
        split: false,
        ui_sets: crate::ui_sets().to_vec(),
        app: AppInfo::default(),
        asset_root_from: None,
        app_dir: None,
        context: None,
        allow_design_modules: false,
        validate_output: false,
        extension: None,
    })?;
    Ok(bundle.native_use)
}

/// The identity a package of `config`'s app carries (after `--id`,
/// `--name`, `--version` and `--build`, with the defaults the package
/// writers use: [`crate::package::name_and_id`], `1.0.0`, build `1`), so
/// `appInfo()` reports what the package says it is.
pub(crate) fn app_info(entry: &Path, config: &crate::package::AppConfig) -> AppInfo {
    let (name, id) = crate::package::name_and_id(entry, config);
    let mut info = AppInfo::default();
    info.id = Some(id);
    info.name = Some(name);
    info.version = Some(config.version.clone().unwrap_or_else(|| "1.0.0".to_owned()));
    info.build = Some(u64::from(config.build.unwrap_or(1)));
    info
}

#[allow(clippy::too_many_arguments)]
fn compile_with(
    entry: &Path,
    release: bool,
    split: bool,
    skip_bytecode: bool,
    strip: nsh_js::Strip,
    app: AppInfo,
    context: Option<&BuildContext>,
    allow_design_modules: bool,
) -> Result<Built, BuildError> {
    let start = Instant::now();
    let mut bundle = nsh_bundler::bundle(&BundleOptions {
        entry: entry.to_path_buf(),
        minify: release,
        development: !release,
        split,
        ui_sets: crate::ui_sets().to_vec(),
        app,
        asset_root_from: None,
        app_dir: crate::entry::app_dir_override().map(Path::to_path_buf),
        context: context.cloned(),
        validate_output: skip_bytecode,
        allow_design_modules,
        extension: None,
    })?;
    let mut chunk_native_use = std::mem::take(&mut bundle.chunk_native_use);
    // Web packages execute JS source natively in the browser and never ship QuickJS bytecode.
    let (bytecode, chunks) = if skip_bytecode {
        let chunks = bundle
            .chunks
            .into_iter()
            .map(|c| BuiltChunk {
                native_use: chunk_native_use.remove(&c.id),
                id: c.id,
                code: c.code,
                bytecode: Vec::new(),
                source_map: c.source_map,
            })
            .collect();
        (Vec::new(), chunks)
    } else {
        let sources: Vec<(&str, &str)> =
            std::iter::once((nsh_js::BUNDLE_NAME, bundle.code.as_str()))
                .chain(
                    bundle
                        .chunks
                        .iter()
                        .map(|c| (c.id.as_str(), c.code.as_str())),
                )
                .collect();
        let mut compiled =
            nsh_js::compile_chunk_bytecode(&bundle.code, &sources, strip, &crate::ui_sets())?
                .into_iter();
        let bytecode = compiled.next().expect("entry bytecode");
        let chunks = bundle
            .chunks
            .into_iter()
            .zip(compiled)
            .map(|(c, bytecode)| BuiltChunk {
                native_use: chunk_native_use.remove(&c.id),
                id: c.id,
                code: c.code,
                bytecode,
                source_map: c.source_map,
            })
            .collect();
        (bytecode, chunks)
    };
    Ok(Built {
        code: bundle.code,
        bytecode,
        source_map: bundle.source_map,
        chunks,
        entry_imports: bundle.entry_imports,
        assets: assets(&bundle.asset_root, &bundle.assets).map_err(|e| BuildError {
            colored: format!("{e:#}"),
            plain: format!("{e:#}"),
        })?,
        asset_root: Some(bundle.asset_root),
        watch_files: bundle.watch_files,
        glob_dirs: bundle.glob_dirs,
        glob_patterns: bundle.glob_patterns,
        capabilities: bundle.capabilities,
        url_schemes: bundle.links.schemes().to_vec(),
        ui_sets: imported_sets(&bundle.natives),
        native_use: Some(bundle.native_use),
        entry_native_use: Some(bundle.entry_native_use),
        elapsed: start.elapsed(),
        rust_root: false,
    })
}

/// Bundles `entry` for development with hot module replacement: the whole
/// app as one script plus the modules, to compute later updates. Its
/// `bytecode` is empty: the dev server sends the update first and compiles
/// the script with [`hot_bytecode`] after (`nsh_dev::DevServer::publish_hot`).
#[cfg(test)]
pub(crate) fn compile_hot(entry: &Path) -> Result<(Built, nsh_bundler::HotBundle), BuildError> {
    compile_hot_with_context(entry, None, false)
}

/// [`compile_hot`] with an explicit [`BuildContext`].
#[cfg(test)]
pub(crate) fn compile_hot_with_context(
    entry: &Path,
    context: Option<&BuildContext>,
    allow_design_modules: bool,
) -> Result<(Built, nsh_bundler::HotBundle), BuildError> {
    let start = Instant::now();
    let hot = nsh_bundler::bundle_hot_with_options(&nsh_bundler::HotOptions {
        entry: entry.to_path_buf(),
        app_dir: crate::entry::app_dir_override().map(Path::to_path_buf),
        ui_sets: crate::ui_sets().to_vec(),
        context: context.cloned(),
        allow_design_modules,
    })?;
    finish_hot_build(hot, start)
}

#[cfg(test)]
fn finish_hot_build(
    hot: nsh_bundler::HotBundle,
    start: Instant,
) -> Result<(Built, nsh_bundler::HotBundle), BuildError> {
    let (code, source_map) = hot.script();
    let built = hot_built(&hot, code, source_map, start.elapsed())?;
    Ok((built, hot))
}

/// Assembles [`Built`] metadata around a [`nsh_bundler::HotBundle`] and its
/// already-joined script (allowing callers to skip `HotBundle::script()` when
/// an incremental rebuild produced [`nsh_bundler::HotPatch::Unchanged`]).
pub(crate) fn hot_built(
    hot: &nsh_bundler::HotBundle,
    code: String,
    source_map: Option<String>,
    elapsed: Duration,
) -> Result<Built, BuildError> {
    Ok(Built {
        code,
        bytecode: Vec::new(),
        source_map,
        chunks: Vec::new(),
        entry_imports: Vec::new(),
        assets: assets(&hot.asset_root, &hot.assets).map_err(|e| BuildError {
            colored: format!("{e:#}"),
            plain: format!("{e:#}"),
        })?,
        asset_root: Some(hot.asset_root.clone()),
        watch_files: hot.watch_files.clone(),
        glob_dirs: hot.glob_dirs.clone(),
        glob_patterns: hot.glob_patterns.clone(),
        capabilities: hot.capabilities.clone(),
        url_schemes: hot.links.schemes().to_vec(),
        ui_sets: imported_sets(hot.natives()),
        native_use: None,
        entry_native_use: None,
        elapsed,
        rust_root: false,
    })
}

/// The QuickJS bytecode of a development script ([`compile_hot`]'s `code`):
/// its functions' source text left out, their lines kept for stack traces.
pub(crate) fn hot_bytecode(code: &str) -> Result<Vec<u8>, BuildError> {
    Ok(nsh_js::compile_bytecode_with(
        code,
        nsh_js::Strip::Source,
        &crate::ui_sets(),
    )?)
}

/// Bundles `entry` into `out/bundle.js`, `out/bundle.js.map` and
/// `out/bundle.nshc`; `split`: with each chunk next to them
/// (`Screen.js`, `Screen.js.map`, `Screen.nshc`).
/// A Rust app (`nsh.json` `"root"`, its crates built before this command
/// line ran) writes only `app.json` and its crates' assets: its runners
/// mount the root.
pub(crate) fn build(
    entry: &Path,
    out: &Path,
    release: bool,
    bytecode_only: bool,
    split: bool,
    context: &BuildContext,
) -> anyhow::Result<()> {
    let built = if crate::rust_app::is_root(entry) {
        rust_root_for(entry)?
    } else {
        compile_with_context(entry, release, split, None, Some(context))
            .map_err(|e| e.into_error(entry))?
    };
    fs::create_dir_all(out).with_context(|| format!("create {}", out.display()))?;
    let map = built.source_map.as_deref().unwrap_or_default();
    let mut files: Vec<(String, &[u8])> = Vec::new();
    let mut remove_stale: Vec<String> = Vec::new();
    if built.rust_root {
        // No bundle; one left from a TSX entry would not be this app.
        remove_stale.extend([
            "bundle.js".to_owned(),
            "bundle.js.map".to_owned(),
            "bundle.nshc".to_owned(),
        ]);
    } else if bytecode_only {
        files.push(("bundle.nshc".to_owned(), &built.bytecode[..]));
        remove_stale.extend(["bundle.js".to_owned(), "bundle.js.map".to_owned()]);
    } else {
        files.push(("bundle.js".to_owned(), built.code.as_bytes()));
        files.push(("bundle.js.map".to_owned(), map.as_bytes()));
        files.push(("bundle.nshc".to_owned(), &built.bytecode[..]));
    }
    for chunk in &built.chunks {
        let stem = chunk.id.strip_suffix(".js").unwrap_or(&chunk.id);
        let map = chunk.source_map.as_deref().unwrap_or_default();
        if bytecode_only {
            files.push((format!("{stem}.nshc"), &chunk.bytecode[..]));
            remove_stale.push(chunk.id.clone());
            remove_stale.push(format!("{}.map", chunk.id));
        } else {
            files.push((chunk.id.clone(), chunk.code.as_bytes()));
            files.push((format!("{}.map", chunk.id), map.as_bytes()));
            files.push((format!("{stem}.nshc"), &chunk.bytecode[..]));
        }
    }
    for name in remove_stale {
        let _ = fs::remove_file(out.join(name));
    }
    for (name, bytes) in files {
        let path = out.join(name);
        fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
    }
    // The app's id, which names where it keeps its data, and the links it
    // claims (`Bundle::read`).
    let app = out.join("app.json");
    let id = crate::package::app_id(entry)?;
    let config = crate::package::read_config(&dunce::canonicalize(entry)?)?;
    let links = config.app_links();
    fs::write(
        &app,
        crate::package::app_json(
            {
                let mut info = serde_json::json!({ "id": id });
                config.add_file_types_to_app_json(&mut info);
                config.add_data_dir_to_app_json(&mut info);
                if let Some(application) = &config.application {
                    info["application"] = application.clone();
                }
                info
            },
            &links,
            config.window.as_ref(),
        ),
    )
    .with_context(|| format!("write {}", app.display()))?;
    let declared = out.join("capabilities.json");
    match built.capabilities_json() {
        Some(json) => {
            fs::write(&declared, json).with_context(|| format!("write {}", declared.display()))?
        }
        None => {
            let _ = fs::remove_file(&declared);
        }
    }
    // Assets keep their resolved logical paths: `asset:/img/a.png` -> `out/assets/img/a.png`.
    let packaged_assets = built.assets_for_context(context)?;
    let assets_dir = out.join("assets");
    for asset in &packaged_assets {
        asset.write_to(&assets_dir)?;
    }
    let assets = match packaged_assets.len() {
        0 => String::new(),
        1 => ", 1 asset".to_owned(),
        n => format!(", {n} assets"),
    };
    if built.rust_root {
        ui::done(format!(
            "built the Rust app {} into {} {}",
            ui::path(entry),
            ui::path(out),
            ui::dim(format!("(no bundle: its runners mount the root{assets})"))
        ));
    } else {
        ui::done(format!(
            "built {} into {} {}",
            ui::path(entry),
            ui::path(out),
            built.summary(&assets)
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// Separates development bundling, hot-script assembly and QuickJS compilation
    /// (which the hot update no longer waits for).
    /// Run with `cargo test -p nsh-cli bench_dev_startup -- --ignored --nocapture`.
    #[test]
    #[ignore = "startup measurement on the counter and gallery"]
    fn bench_dev_startup() {
        use std::time::Instant;

        let sets = crate::ui_sets();
        for app in ["counter", "gallery"] {
            let entry = PathBuf::from(format!("../../examples/{app}/App.tsx"));
            for run in 0..3 {
                let start = Instant::now();
                let hot = nsh_bundler::bundle_hot(&entry, &sets).unwrap();
                let bundled = start.elapsed();
                let start = Instant::now();
                let (code, _) = hot.script();
                let assembled = start.elapsed();
                let start = Instant::now();
                let bytecode = super::hot_bytecode(&code).unwrap();
                let compiled = start.elapsed();
                assert!(!bytecode.is_empty());
                // A rebuild of the same script keeps its bytecode
                // (`DevServer::publish_hot`): the comparison it costs instead.
                let again = code.clone();
                let start = Instant::now();
                assert!(std::hint::black_box(again.as_bytes()) == code.as_bytes());
                let compared = start.elapsed();
                // What keeping the functions' source text would cost.
                let unstripped = nsh_js::compile_bytecode_with(&code, false, &sets).unwrap();
                eprintln!(
                    "{app} run {run}: bundle {bundled:?}, script {assembled:?}, bytecode {compiled:?} (the update goes out after {:?}, was {:?}; the same script again: {compared:?}); {} source bytes, {} bytecode bytes ({} with function source)",
                    bundled + assembled,
                    bundled + assembled + compiled,
                    code.len(),
                    bytecode.len(),
                    unstripped.len()
                );
            }
        }
    }

    #[test]
    fn hosts_must_serve_the_ui_sets_an_app_imports() {
        let natives = ["nsh", "nsh/mobile", "nsh/base"].map(String::from);
        assert_eq!(super::imported_sets(&natives), ["nsh/base"]);
    }

    #[test]
    fn imported_assets_keep_their_paths_under_the_app() {
        let assets = super::assets(
            Path::new("/app"),
            &[PathBuf::from("img/a.png"), PathBuf::from("b.ttf")],
        )
        .unwrap();
        let paths: Vec<_> = assets
            .iter()
            .map(|a| (a.path.as_str(), a.source.clone()))
            .collect();
        assert_eq!(
            paths,
            [
                ("b.ttf", PathBuf::from("/app/b.ttf")),
                ("img/a.png", PathBuf::from("/app/img/a.png")),
            ]
        );
    }

    #[test]
    fn a_package_ships_the_files_of_its_target() {
        use nsh_core::platform::Os;
        let file = |path: &str, targets: &[Os]| crate::build::Asset {
            path: path.to_owned(),
            source: PathBuf::from(path),
            targets: targets.to_vec(),
            from_nshm: false,
        };
        let built = crate::build::Built {
            assets: vec![
                file("all.png", &[]),
                file("web.json", &[Os::Web]),
                file("phones.json", &[Os::Ios, Os::Android]),
            ],
            ..crate::build::rust_root()
        };
        let paths = |target| {
            built
                .assets_for(target)
                .map(|a| a.path.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(Some(Os::Web)), ["all.png", "web.json"]);
        assert_eq!(paths(Some(Os::MacOs)), ["all.png"]);
        assert_eq!(paths(Some(Os::Ios)), ["all.png", "phones.json"]);
    }

    #[test]
    fn a_targeted_build_passes_the_platform_id_to_app_info() {
        let dir = std::env::temp_dir().join(format!("nsh-cli-build-app-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("App.tsx");
        std::fs::write(
            &entry,
            "import { appInfo } from 'nsh'; console.log(appInfo().id);",
        )
        .unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{ "id": "com.acme.notes-app.2x" }"#).unwrap();
        let config = crate::package::read_config(&entry).unwrap();
        let id = config.id.as_deref().unwrap();
        let android_id = crate::android::derive_application_id(id).unwrap();
        let plain = super::compile(&entry, true).unwrap();
        assert!(plain.code.contains(id), "{}", plain.code);
        let built = super::compile_with_id(&entry, true, Some(&android_id)).unwrap();
        assert!(
            built.code.contains("com.acme.notes_app.a2x"),
            "{}",
            built.code
        );
        assert!(!built.code.contains(id), "{}", built.code);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An entry below its app (`tests/SubApp.tsx`, which a test opens)
    /// ships the files it imports from anywhere in the app, named from the
    /// app's directory as the app's own entry names them (#1483).
    #[test]
    fn an_entry_below_its_app_ships_assets_named_from_the_app() {
        let dir = std::env::temp_dir().join(format!("nsh-cli-sub-assets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("nsh.json"), "{}").unwrap();
        std::fs::write(dir.join("App.tsx"), "export {};\n").unwrap();
        // A PNG's header: all the bundler reads of it.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(4u32.to_be_bytes());
        png.extend(4u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        std::fs::write(dir.join("assets/dot.png"), &png).unwrap();
        std::fs::write(
            dir.join("tests/SubApp.tsx"),
            "import { Image, mount } from \"nsh\";\nimport dot from \"../assets/dot.png\";\nmount(() => <Image src={dot} />);\n",
        )
        .unwrap();
        let root = dunce::canonicalize(&dir).unwrap();
        let check = |built: &super::Built| {
            assert!(
                built.code.contains("\"asset:/assets/dot.png\""),
                "{}",
                built.code
            );
            let asset = built
                .assets
                .iter()
                .find(|a| a.path == "assets/dot.png")
                .expect("the image ships");
            assert_eq!(asset.source, root.join("assets/dot.png"));
            assert!(asset.source.is_file());
            assert_eq!(built.asset_root.as_deref(), Some(root.as_path()));
        };
        let entry = dir.join("tests/SubApp.tsx");
        check(&super::compile(&entry, false).unwrap());
        check(&super::compile_hot(&entry).unwrap().0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn assets_for_context_prunes_by_platform_and_brand_and_emits_pruned_manifest() {
        use std::collections::BTreeMap;

        use nsh_core::{element::BuildContext, platform::Os};

        let dir =
            std::env::temp_dir().join(format!("nsh-cli-asset-context-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pkg_dir = dir.join("acme-ui/assets");
        for (rel, data) in [
            (
                "assets.toml",
                r#"
namespaces = ["brand", "platform"]

[[asset]]
path = "brand/acme/logo.svg"
alias = "brand/logo.svg"
kind = "illustration"
title = "Acme Logo"
when = { brand = "acme" }

[[asset]]
path = "brand/globex/logo.svg"
alias = "brand/logo.svg"
kind = "illustration"
title = "Globex Logo"
when = { brand = "globex" }

[[asset]]
path = "ios/only.svg"
kind = "icon"
when = { platform = "ios" }

[[asset]]
path = "android/only.svg"
kind = "icon"
when = { platform = "android" }
"#
                .as_bytes(),
            ),
            ("brand/acme/logo.svg", b"<svg/>"),
            ("brand/globex/logo.svg", b"<svg/>"),
            ("ios/only.svg", b"<svg/>"),
            ("android/only.svg", b"<svg/>"),
        ] {
            let full = pkg_dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, data).unwrap();
        }

        let make_asset = |rel: &str| crate::build::Asset {
            path: format!("@acme-ui/{rel}"),
            source: pkg_dir.join(rel),
            targets: Vec::new(),
            from_nshm: false,
        };
        let built = crate::build::Built {
            assets: vec![
                make_asset("assets.toml"),
                make_asset("brand/acme/logo.svg"),
                make_asset("brand/globex/logo.svg"),
                make_asset("ios/only.svg"),
                make_asset("android/only.svg"),
            ],
            ..crate::build::rust_root()
        };

        let acme_ios = BuildContext::from_target(
            Some(Os::Ios),
            true,
            &[],
            &BTreeMap::from([("brand".to_owned(), vec!["acme".to_owned()])]),
        );
        let ios_assets = built.assets_for_context(&acme_ios).unwrap();
        let ios_paths: Vec<&str> = ios_assets.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(
            ios_paths,
            [
                "@acme-ui/assets.toml",
                "@acme-ui/brand/logo.svg",
                "@acme-ui/ios/only.svg",
            ]
        );
        let ios_logo = ios_assets
            .iter()
            .find(|a| a.path == "@acme-ui/brand/logo.svg")
            .unwrap();
        assert_eq!(
            ios_logo.content,
            crate::build::PackagedAssetContent::File(pkg_dir.join("brand/acme/logo.svg"))
        );
        let ios_toml = String::from_utf8(
            ios_assets
                .iter()
                .find(|a| a.path == "@acme-ui/assets.toml")
                .unwrap()
                .read_bytes()
                .unwrap(),
        )
        .unwrap();
        assert!(ios_toml.contains("title = \"Acme Logo\""), "{ios_toml}");
        assert!(ios_toml.contains("ios/only.svg"), "{ios_toml}");
        assert!(!ios_toml.contains("Globex Logo"), "{ios_toml}");
        assert!(!ios_toml.contains("android/only.svg"), "{ios_toml}");

        let globex_android = BuildContext::from_target(
            Some(Os::Android),
            true,
            &[],
            &BTreeMap::from([("brand".to_owned(), vec!["globex".to_owned()])]),
        );
        let android_assets = built.assets_for_context(&globex_android).unwrap();
        let android_paths: Vec<&str> = android_assets.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(
            android_paths,
            [
                "@acme-ui/android/only.svg",
                "@acme-ui/assets.toml",
                "@acme-ui/brand/logo.svg",
            ]
        );
        let android_logo = android_assets
            .iter()
            .find(|a| a.path == "@acme-ui/brand/logo.svg")
            .unwrap();
        assert_eq!(
            android_logo.content,
            crate::build::PackagedAssetContent::File(pkg_dir.join("brand/globex/logo.svg"))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn web_package_skips_unused_quickjs_bytecode_while_native_and_split_keep_it() {
        let dir = std::env::temp_dir().join(format!("nsh-cli-web-bytecode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lazy.ts"),
            "export const answer = 42;
",
        )
        .unwrap();
        let entry = dir.join("App.tsx");
        std::fs::write(
            &entry,
            r#"import { Text, mount } from "nsh";
const load = () => import("./lazy");
mount(() => <Text>{String(typeof load)}</Text>);
"#,
        )
        .unwrap();
        let config = crate::package::AppConfig::default();

        let web = super::compile_package(&entry, true, &config).unwrap();
        assert!(!web.code.is_empty());
        assert!(web.bytecode.is_empty());
        assert!(!web.chunks.is_empty());
        assert!(
            web.chunks
                .iter()
                .all(|c| !c.code.is_empty() && c.bytecode.is_empty())
        );
        assert!(!web.summary("").contains("bytecode"));

        let native = super::compile_package(&entry, false, &config).unwrap();
        assert!(!native.bytecode.is_empty());
        assert!(native.summary("").contains("bytecode"));

        let split = super::compile_split(&entry, false).unwrap();
        assert!(!split.bytecode.is_empty());
        assert!(!split.chunks.is_empty());
        assert!(split.chunks.iter().all(|c| !c.bytecode.is_empty()));
        assert!(split.summary("").contains("bytecode"));

        // Skipping QuickJS bytecode must still reject invalid regex syntax in
        // both entry modules and lazy JS chunks, while leaving default
        // bundler runs (native builds) governed by QuickJS as before.
        std::fs::write(
            &entry,
            "export const check = (x: string) => /[z-a]/.test(x);
",
        )
        .unwrap();
        assert!(
            nsh_bundler::bundle(&nsh_bundler::BundleOptions {
                entry: entry.clone(),
                minify: true,
                ..Default::default()
            })
            .is_ok(),
            "default bundler path (validate_output = false) must not gate native builds on oxc regex parsing"
        );
        let entry_err = super::compile_package(&entry, true, &config)
            .err()
            .expect("invalid entry regex must fail web package");
        assert!(
            entry_err.plain.to_lowercase().contains("range")
                || entry_err
                    .plain
                    .to_lowercase()
                    .contains("regular expression"),
            "{}",
            entry_err.plain
        );

        std::fs::write(
            dir.join("bad_lazy.js"),
            "export const check = (x) => /[z-a]/.test(x);
",
        )
        .unwrap();
        std::fs::write(
            &entry,
            r#"import { Text, mount } from "nsh";
const load = () => import("./bad_lazy.js");
mount(() => <Text>{String(typeof load)}</Text>);
"#,
        )
        .unwrap();
        let chunk_err = super::compile_package(&entry, true, &config)
            .err()
            .expect("invalid lazy chunk regex must fail web package");
        assert!(
            chunk_err.plain.to_lowercase().contains("range")
                || chunk_err
                    .plain
                    .to_lowercase()
                    .contains("regular expression"),
            "{}",
            chunk_err.plain
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pure_asset_nshm_builds_expands_manifest_and_serves_in_dev() {
        use nsh_core::element::BuildContext;

        let root =
            std::env::temp_dir().join(format!("nsh-cli-pure-asset-nshm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("app");
        let theme = root.join("tinto-theme");
        let out = root.join("out");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(theme.join("assets/themes/tinto/bindings")).unwrap();
        std::fs::create_dir_all(theme.join("assets/themes/tinto/draft")).unwrap();

        std::fs::write(
            theme.join("nsh.json"),
            r#"{
                "name": "tinto-theme",
                "version": "0.13.1",
                "nsh": ">=0.1",
                "sideEffects": false,
                "assets": "assets"
            }"#,
        )
        .unwrap();
        std::fs::write(
            theme.join("assets/assets.toml"),
            r#"
namespaces = ["themes"]

[[asset]]
path = "themes/tinto/tinto.resolver.json"
kind = "theme"
namespace = "themes"
tags = ["theme", "tinto", "resolver"]

[[asset]]
path = "themes/tinto/**/*.tokens.json"
exclude = ["themes/tinto/draft/**"]
kind = "theme"
namespace = "themes"
tags = ["theme", "tinto"]
"#,
        )
        .unwrap();
        std::fs::write(
            theme.join("assets/themes/tinto/tinto.resolver.json"),
            r#"{"name":"tinto","version":"2025.10"}"#,
        )
        .unwrap();
        std::fs::write(
            theme.join("assets/themes/tinto/primitives.dimensions.tokens.json"),
            r#"{"primitives":{}}"#,
        )
        .unwrap();
        std::fs::write(
            theme.join("assets/themes/tinto/bindings/tinto.components.tokens.json"),
            r#"{"tinto":{}}"#,
        )
        .unwrap();
        std::fs::write(
            theme.join("assets/themes/tinto/draft/unused.tokens.json"),
            r#"{"draft":{}}"#,
        )
        .unwrap();

        std::fs::write(
            app.join("nsh.json"),
            r#"{
                "name": "Preview",
                "id": "dev.tinto.preview",
                "dependencies": {
                    "tinto-theme": { "path": "../tinto-theme" }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            app.join("nsh.lock"),
            r#"{
                "version": 2,
                "packages": [
                    {
                        "name": "tinto-theme",
                        "version": "0.13.1",
                        "path": "../tinto-theme",
                        "assets": "assets",
                        "sideEffects": false
                    }
                ]
            }"#,
        )
        .unwrap();
        let entry = app.join("App.tsx");
        std::fs::write(
            &entry,
            "import { mount, Text } from \"nsh\";\nmount(() => <Text>hi</Text>);\n",
        )
        .unwrap();

        // 1. `build::build` writes `@tinto-theme/...` files and expanded concrete `assets.toml`.
        super::build(&entry, &out, false, false, false, &BuildContext::new()).unwrap();
        assert!(
            out.join("assets/@tinto-theme/themes/tinto/tinto.resolver.json")
                .is_file()
        );
        assert!(
            out.join("assets/@tinto-theme/themes/tinto/primitives.dimensions.tokens.json")
                .is_file()
        );
        assert!(
            out.join("assets/@tinto-theme/themes/tinto/bindings/tinto.components.tokens.json")
                .is_file()
        );
        assert!(
            !out.join("assets/@tinto-theme/themes/tinto/draft/unused.tokens.json")
                .exists(),
            "excluded glob files must not ship"
        );

        let expanded_toml =
            std::fs::read_to_string(out.join("assets/@tinto-theme/assets.toml")).unwrap();
        assert!(
            !expanded_toml.contains("**"),
            "globs must be expanded to concrete paths: {expanded_toml}"
        );
        assert!(
            !expanded_toml.contains("draft/unused"),
            "excluded files must not appear in expanded manifest: {expanded_toml}"
        );
        assert!(
            expanded_toml.contains("path = \"themes/tinto/tinto.resolver.json\""),
            "{expanded_toml}"
        );
        assert!(
            expanded_toml.contains("tags = [\"theme\", \"tinto\", \"resolver\"]"),
            "exact entry metadata preserved: {expanded_toml}"
        );
        assert!(
            expanded_toml.contains("path = \"themes/tinto/primitives.dimensions.tokens.json\""),
            "{expanded_toml}"
        );
        assert!(
            expanded_toml.contains("path = \"themes/tinto/bindings/tinto.components.tokens.json\""),
            "{expanded_toml}"
        );
        // Each concrete path appears exactly once.
        assert_eq!(
            expanded_toml
                .matches("path = \"themes/tinto/tinto.resolver.json\"")
                .count(),
            1
        );

        // 2. `compile_hot` collects the same pure-asset nshm files.
        let (hot_built, _) = super::compile_hot(&entry).unwrap();
        assert!(
            hot_built
                .assets
                .iter()
                .any(|a| a.path == "@tinto-theme/themes/tinto/tinto.resolver.json")
        );

        // 3. `DevSession` serves `@tinto-theme/assets.toml`, resolver, and nested `$ref` files.
        let session = crate::dev::DevSession::start(
            &entry,
            crate::dev::Listen::new(0, false),
            false,
            None,
            None,
        )
        .unwrap();
        let port = session.port();
        for (url_path, expected) in [
            (
                "@tinto-theme/assets.toml",
                "themes/tinto/bindings/tinto.components.tokens.json",
            ),
            (
                "@tinto-theme/themes/tinto/tinto.resolver.json",
                "\"2025.10\"",
            ),
            (
                "@tinto-theme/themes/tinto/bindings/tinto.components.tokens.json",
                "\"tinto\"",
            ),
        ] {
            let url = format!("http://127.0.0.1:{port}/assets/{url_path}");
            let body = ureq::get(&url)
                .call()
                .unwrap_or_else(|e| panic!("GET {url}: {e}"))
                .into_body()
                .read_to_string()
                .unwrap();
            assert!(body.contains(expected), "{url}: {body}");
        }
        drop(session);

        // 4. Pure-asset nshm WITHOUT `assets.toml` synthesizes concrete `files = [...]`.
        std::fs::remove_file(theme.join("assets/assets.toml")).unwrap();
        let synthesized = super::resolve_assets_for_context(
            &super::nshm_assets(&app).unwrap(),
            &BuildContext::new(),
        )
        .unwrap();
        let manifest_asset = synthesized
            .iter()
            .find(|a| a.path == "@tinto-theme/assets.toml")
            .expect("synthesized manifest emitted");
        let manifest_text = String::from_utf8(manifest_asset.read_bytes().unwrap()).unwrap();
        assert!(
            manifest_text.contains("\"themes/tinto/tinto.resolver.json\""),
            "{manifest_text}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn build_release_bytecode_only_omits_js_and_maps() {
        let root = std::env::temp_dir().join(format!(
            "nsh-cli-bytecode-only-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let out = root.join("dist");
        std::fs::create_dir_all(&out).unwrap();
        let entry = root.join("App.tsx");
        std::fs::write(
            &entry,
            r#"import { View, Text, mount } from "nsh";
            mount(() => <View><Text>ok</Text></View>);"#,
        )
        .unwrap();
        // Pre-populate stale bundle.js and bundle.js.map to verify cleanup too.
        std::fs::write(out.join("bundle.js"), "stale").unwrap();
        std::fs::write(out.join("bundle.js.map"), "stale-map").unwrap();

        super::build(
            &entry,
            &out,
            true,
            true,
            false,
            &super::BuildContext::new(),
        )
        .unwrap();
        assert!(out.join("bundle.nshc").is_file(), "bundle.nshc must exist");
        assert!(out.join("app.json").is_file(), "app.json must exist");
        assert!(!out.join("bundle.js").exists(), "bundle.js must be omitted/removed");
        assert!(
            !out.join("bundle.js.map").exists(),
            "bundle.js.map must be omitted/removed"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn target_specific_registrations_for_the_same_path_do_not_shadow_each_other() {
        use nsh_core::platform::Os;
        let asset = |path: &str, src: &str, targets: &[Os]| super::Asset {
            path: path.to_owned(),
            source: PathBuf::from(src),
            targets: targets.to_vec(),
            from_nshm: false,
        };
        let built = super::Built {
            assets: super::sort_assets([
                asset("@pkg/data.bin", "web.bin", &[Os::Web]),
                asset("@pkg/data.bin", "apple.bin", &[Os::Ios, Os::MacOs]),
                asset("@pkg/data.bin", "apple-dup.bin", &[Os::Ios]),
                asset("@pkg/shared.txt", "shared.txt", &[]),
            ]),
            ..super::rust_root()
        };
        let pick = |os| {
            built
                .assets_for(Some(os))
                .map(|a| (a.path.as_str(), a.source.to_str().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pick(Os::Web),
            [
                ("@pkg/data.bin", "web.bin"),
                ("@pkg/shared.txt", "shared.txt")
            ]
        );
        assert_eq!(
            pick(Os::Ios),
            [
                ("@pkg/data.bin", "apple.bin"),
                ("@pkg/shared.txt", "shared.txt")
            ]
        );
        assert_eq!(
            pick(Os::MacOs),
            [
                ("@pkg/data.bin", "apple.bin"),
                ("@pkg/shared.txt", "shared.txt")
            ]
        );
        assert_eq!(pick(Os::Linux), [("@pkg/shared.txt", "shared.txt")]);
    }
}
