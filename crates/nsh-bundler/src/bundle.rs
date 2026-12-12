//! Bundling an app (rolldown): release bundles and development bundles
//! with hot module replacement.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use rolldown::{
    Bundler, BundlerOptions, InputItem, OutputFormat, Platform, RawMinifyOptions,
    RawMinifyOptionsDetailed, SourceMapType, plugin::Pluginable,
};
use rolldown_common::{
    ChunkFilenamesOutputOption, CodeSplittingMode, EsModuleFlag, InlineConstOption, Output,
    OutputExports, SanitizeFilename,
};

use crate::{app_dir::app_dir, compile, compile::strip_ansi, plugin};

/// What to bundle and how.
#[derive(Debug, Clone, Default)]
pub struct BundleOptions {
    /// Entry module (usually `App.tsx`).
    pub entry: PathBuf,
    /// Minify the output (release builds).
    pub minify: bool,
    /// A development build, as `appInfo()` reports it.
    pub development: bool,
    /// The app's id, name, version and build number in place of
    /// `nsh.json`'s, as `appInfo()` reports them.
    pub app: AppInfo,
    /// Split what `import()` loads into chunks of their own
    /// ([`Bundle::chunks`]), loaded on demand (published web apps);
    /// otherwise the bundle holds the whole app, dynamically imported
    /// modules included.
    pub split: bool,
    /// The UI sets the hosts serve, described (`nsh_base::registry()`
    /// and an app's own, as `SetDescription`s): their modules stay imports.
    pub ui_sets: Vec<nsh_core::element::description::SetDescription>,
    /// A file whose app's directory is the asset root
    /// ([`Bundle::asset_root`]) in place of the entry's: the test file of
    /// the entry `nsh test` makes for it, which may be written anywhere
    /// (`nsh_testing::TestRun::work_dir`), so that the files the test file
    /// imports are named from its app. The theme, capabilities and
    /// resolution stay the entry's. `None`: the entry's.
    pub asset_root_from: Option<PathBuf>,
    /// The app's directory when the entry is a module kept outside it
    /// (`nsh run --app <dir>`, a tool's entry): its `nsh.json` (theme,
    /// capabilities, resolution, main window, translations) and the root
    /// its assets are named from ([`Bundle::asset_root`]). `None`: found
    /// from the entry's directory, as an app's own entry is.
    pub app_dir: Option<PathBuf>,
    /// Active build context dimensions (`platform`, `formFactor`, `env`,
    /// `locale`, and custom dimensions from `nsh.json` / `--context` /
    /// `--profile`): injected as `process.env.NSH_CONTEXT_*` and
    /// `import.meta.env.NSH_CONTEXT_*` defines, used to resolve aliased UI-set
    /// assets and refuse static imports of assets excluded by `when`.
    pub context: Option<nsh_core::element::BuildContext>,
    /// Validate JS and regular-expression syntax on the emitted entry and
    /// chunks during the `NativeUse` pass (used when QuickJS bytecode
    /// compilation is skipped, e.g. `nsh package --target web`).
    pub validate_output: bool,
    /// Allow importing design-only modules (`*.design.{ts,tsx}`,
    /// `*.meta.{ts,tsx}`). Default `false`: refused whenever `nsh.json`
    /// `build.strictDesignIsolation` is true (the default). Set `true` only
    /// for `nsh test` and design-host (`NSH_DESIGN_SOCKET`) runs.
    pub allow_design_modules: bool,
    /// Bundles an extension package with this id (`docs/dev/extensions.md`)
    /// instead of an app: the entry's default export (the `activate` its
    /// host calls) is its interface and must be there; it sets up nothing
    /// the app does (themes, app information and translations are the
    /// host's); the `asset:/` URLs of its files start with `ext/<id>/`; and
    /// an import neither of a native module (`ui_sets`: NSH's and its
    /// host's) nor of a file it can bundle is refused as an extension's.
    /// Not with [`BundleOptions::split`].
    pub extension: Option<String>,
}

/// What to bundle for hot module replacement and how.
#[derive(Debug, Clone, Default)]
pub struct HotOptions {
    /// Entry module (usually `App.tsx`).
    pub entry: PathBuf,
    /// The app's directory when the entry is a module kept outside it
    /// (`nsh run --app <dir>`, a tool's entry); `None`: found from `entry`.
    pub app_dir: Option<PathBuf>,
    /// The UI sets the hosts serve, described.
    pub ui_sets: Vec<nsh_core::element::description::SetDescription>,
    /// Active build context dimensions.
    pub context: Option<nsh_core::element::BuildContext>,
    /// Allow importing design-only modules (`*.design.{ts,tsx}`,
    /// `*.meta.{ts,tsx}`). Default `false`: refused whenever `nsh.json`
    /// `build.strictDesignIsolation` is true.
    pub allow_design_modules: bool,
}

/// The app's directory: `given` canonical (`BundleOptions::app_dir`), else
/// the one the entry's directory `cwd` belongs to ([`app_dir`]).
fn app_dir_of(
    given: Option<&std::path::Path>,
    cwd: &std::path::Path,
) -> Result<PathBuf, BundleError> {
    match given {
        Some(dir) => dunce::canonicalize(dir).map_err(|e| {
            BundleError::other(format!("app directory not found: {}: {e}", dir.display()))
        }),
        None => Ok(app_dir(cwd)),
    }
}

/// The app's identity a build gives it in place of `nsh.json`'s (what a
/// package is named and versioned as: `nsh package --id … --version 2.0.0
/// --build 7`), as `appInfo()` reports it; `None`: `nsh.json`'s.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct AppInfo {
    /// The id (`nsh.json` `"id"`).
    pub id: Option<String>,
    /// The display name (`nsh.json` `"name"`).
    pub name: Option<String>,
    /// The version (`nsh.json` `"version"`).
    pub version: Option<String>,
    /// The build number (`nsh.json` `"build"`).
    pub build: Option<u64>,
}

/// A failed build, formatted for people.
#[derive(Debug, Clone)]
pub struct BundleError {
    /// With ANSI colors, for terminals.
    pub colored: String,
    /// Plain text, for on-device error screens.
    pub plain: String,
}

impl std::fmt::Display for BundleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.plain)
    }
}

impl std::error::Error for BundleError {}

impl BundleError {
    fn new(diagnostics: Vec<rolldown_error::BuildDiagnostic>) -> Self {
        let render = |color| {
            diagnostics
                .iter()
                .map(|d| d.to_diagnostic().convert_to_string(color))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Self {
            colored: render(true),
            // Plugin messages may carry their own escape codes.
            plain: strip_ansi(&render(false)),
        }
    }

    fn other(err: impl std::fmt::Display) -> Self {
        let message = err.to_string();
        Self {
            colored: message.clone(),
            plain: message,
        }
    }

    /// The imports nothing resolved, from a build's warnings: rolldown
    /// keeps a bare one as an external import, which no host serves, so the
    /// app would build and then fail to load. They fail the build instead;
    /// an extension's (`extension`) say what an extension may import.
    fn unresolved(
        warnings: Vec<rolldown_error::BuildDiagnostic>,
        extension: bool,
    ) -> Result<(), Self> {
        let unresolved: Vec<_> = warnings
            .into_iter()
            .filter(|w| matches!(w.kind(), rolldown_error::EventKind::UnresolvedImport))
            .map(|w| w.with_severity(rolldown_error::Severity::Error))
            .collect();
        if unresolved.is_empty() {
            return Ok(());
        }
        let mut error = Self::new(unresolved);
        let hint = if extension {
            "\nAn extension imports NSH's modules and its host app's native modules (those of the \
             host's crates: pass the host's directory, `--app`), which stay imports, and bundles \
             every other import: a package resolves from a node_modules directory above the \
             importing file; nsh.json \"resolve\" \"alias\" maps an import to a file. It never \
             imports the host's JS: the host hands its API to the extension's `activate`."
        } else {
            "\nA package resolves from a node_modules directory above the importing file; \
             nsh.json \"resolve\" \"alias\" maps an import to a file."
        };
        for text in [&mut error.colored, &mut error.plain] {
            *text = text.replace(", treating it as an external dependency", "") + hint;
        }
        Err(error)
    }
}

/// A bundled app.
#[derive(Debug, Clone)]
pub struct Bundle {
    /// The bundle (the entry chunk, [`nsh_core::js::ENTRY_CHUNK`]): an ES
    /// module importing the native modules.
    pub code: String,
    /// Source map (JSON) from `code` back to the app sources.
    pub source_map: Option<String>,
    /// Shared and lazy chunks, with [`BundleOptions::split`] (else
    /// none), in a stable order.
    pub chunks: Vec<Chunk>,
    /// Static dependency closure needed before evaluating the entry.
    pub entry_imports: Vec<String>,
    /// Asset files the app imports, relative to [`Bundle::asset_root`]
    /// (`asset:/<path>` URIs refer to them).
    pub assets: Vec<PathBuf>,
    /// The directory [`Bundle::assets`] and `asset:/` URLs are relative to:
    /// the app's directory (its `nsh.json`'s; without one, the entry's or
    /// the nearest one up with an `App.tsx`), canonical. Every file the app
    /// imports is inside it, else the build fails.
    pub asset_root: PathBuf,
    /// Source and configuration files read by the build, as absolute paths.
    /// Development servers watch these even outside the entry directory.
    pub watch_files: Vec<PathBuf>,
    /// The directories outside the app that its `import.meta.glob`
    /// patterns search, sorted: development servers watch them recursively,
    /// so that a file added there, in a new directory too, is built.
    pub glob_dirs: Vec<crate::GlobDir>,
    /// Every `import.meta.glob` pattern the build searched, in the app or
    /// outside it, with its directory, sorted: a file one matches
    /// ([`crate::GlobDir::matches`]) is one the build takes, so a
    /// development server rebuilds when one comes, changes or goes.
    pub glob_patterns: Vec<crate::GlobDir>,
    /// The native modules the app imports (`nsh`, `nsh/mobile`,
    /// `nsh/base`, an app's own UI set), sorted: what a host must
    /// serve to run it.
    pub natives: Vec<String>,
    /// What the app's code uses of them, by export, and whether it may read
    /// the global `crypto`: what a runtime built for it must serve.
    pub native_use: crate::NativeUse,
    /// What the entry chunk's own code uses of them: with
    /// [`Bundle::chunk_native_use`], what a packager splitting the runtime
    /// by chunk loads first (`native_use` is the union of all of them).
    pub entry_native_use: crate::NativeUse,
    /// What each chunk's own code uses of them, by chunk id
    /// ([`Chunk::id`]); its static imports' are under their own ids.
    pub chunk_native_use: std::collections::BTreeMap<String, crate::NativeUse>,
    /// What the app declares it may reach (`nsh.json` `capabilities`);
    /// `None` without a declaration.
    pub capabilities: Option<nsh_core::access::Capabilities>,
    /// The links the app claims (`nsh.json` `schemes` and `links`,
    /// checked: [`app_links`]).
    pub links: nsh_core::url_scheme::AppLinks,
    /// The main window's launch options (`nsh.json` `window`), as
    /// `app.json` carries them: JSON, `None` without them or when they
    /// are not valid ([`main_window`]).
    #[doc(hidden)]
    pub main_window: Option<String>,
    /// The app's lifecycle options (`nsh.json` `application`), as
    /// `app.json` carries them: JSON, `None` without them or when they are
    /// not valid ([`application`]).
    #[doc(hidden)]
    pub application: Option<String>,
    /// Wall time spent bundling, in milliseconds.
    pub elapsed_ms: f64,
}

/// A chunk of a split bundle: shared or lazy modules (with what
/// they share with other such chunks), an ES module of its own.
///
/// Chunks import each other and the entry chunk statically, by relative
/// file name (`import { x } from "./bundle.js"`); a dynamic import becomes
/// `__nsh_import("Screen.js", ["shared.js"])` ([`nsh_core::js::IMPORT_CHUNK`]):
/// the chunk and the chunks it imports statically, which the runtime makes
/// available (fetched on the web) before it imports the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Its id: its file name (`Screen.js`), stable from build to build while
    /// the app's modules keep their names. Packagers map ids to files or URLs
    /// (`app.<digest>.js`); the runtime asks for chunks by id.
    pub id: String,
    /// The chunk: an ES module.
    pub code: String,
    /// Source map (JSON) from `code` back to the app sources.
    pub source_map: Option<String>,
    /// The chunks it imports statically (ids, the entry chunk left out).
    pub imports: Vec<String>,
}

/// The `"capabilities"` of the `nsh.json` in `dir` (the app's), checked.
pub fn capabilities(
    dir: &std::path::Path,
) -> Result<Option<nsh_core::access::Capabilities>, BundleError> {
    let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
        return Ok(None);
    };
    let config: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
    // Read as packages are on devices: what this NSH does not know is not
    // granted (a capability of a newer NSH, or a typo), and the build goes
    // on with a warning.
    config
        .get("capabilities")
        .map(|c| {
            let (capabilities, dropped) = nsh_core::access::Capabilities::from_json_lenient(c)
                .map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
            for what in dropped {
                log::warn!(
                    target: "nsh::build",
                    "nsh.json: {what}, not granted (one of a newer NSH, or a typo)"
                );
            }
            Ok(capabilities)
        })
        .transpose()
}

/// The schemes of the `"schemes"` of the `nsh.json` in `dir` (the app's),
/// checked ([`nsh_core::url_scheme::schemes_from_json`]).
pub fn url_schemes(dir: &std::path::Path) -> Result<Vec<String>, BundleError> {
    let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
        return Ok(Vec::new());
    };
    let config: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
    // What it cannot claim is left out (the CLI's `read_config` warns of
    // it).
    let mut schemes = config
        .get("schemes")
        .map(nsh_core::url_scheme::schemes_from_json)
        .unwrap_or_default();
    // The files it opens come as `file:` URLs (`nsh_core::file_type`).
    if nsh_core::file_type::declares_file_types(&config) {
        schemes.push(nsh_core::file_type::FILE_SCHEME.to_owned());
    }
    Ok(schemes)
}

/// The links of the `nsh.json` in `dir` (the app's): its `"schemes"` (and
/// `file:` when it opens files, as [`url_schemes`]) and its `"links"`,
/// checked ([`nsh_core::url_scheme::AppLinks::from_json`]).
pub fn app_links(dir: &std::path::Path) -> Result<nsh_core::url_scheme::AppLinks, BundleError> {
    let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
        return Ok(Default::default());
    };
    let config: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
    // What it cannot claim is left out (the CLI's `read_config` warns of
    // it).
    let mut links = nsh_core::url_scheme::AppLinks::from_json(&config);
    links.set_schemes(url_schemes(dir)?);
    Ok(links)
}

/// The `"window"` of the `nsh.json` in `dir`, the main window's launch
/// options, as JSON: `None` without it, and when it is not valid
/// ([`nsh_core::desktop::MainWindowOptions::from_json`]; the CLI's
/// `read_config` warns of it).
#[doc(hidden)]
pub fn main_window(dir: &std::path::Path) -> Result<Option<String>, BundleError> {
    let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
        return Ok(None);
    };
    let config: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
    Ok(config
        .get("window")
        .filter(|window| nsh_core::desktop::MainWindowOptions::from_json(window).is_ok())
        .map(serde_json::Value::to_string))
}

/// The `"application"` of the `nsh.json` in `dir`, the app's lifecycle
/// options, as JSON: `None` without it, and when it is not valid
/// ([`nsh_core::desktop::ApplicationOptions::from_json`]).
#[doc(hidden)]
pub fn application(dir: &std::path::Path) -> Result<Option<String>, BundleError> {
    let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
        return Ok(None);
    };
    let config: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
    Ok(config
        .get("application")
        .filter(|application| nsh_core::desktop::ApplicationOptions::from_json(application).is_ok())
        .map(serde_json::Value::to_string))
}

/// How bare imports resolve: the `"resolve"` of the app's `nsh.json`,
/// checked.
#[derive(Debug, Default)]
struct ResolveSetup {
    /// The export conditions of npm packages (`None`: `browser`).
    conditions: Option<Vec<String>>,
    /// Specifiers replaced: by a path or another specifier (`None`: an
    /// empty module).
    alias: Vec<(String, Vec<Option<String>>)>,
    /// The Rust modules of the app's nshm (`nsh.lock`,
    /// [`crate::nshm::modules`]): package and specifier.
    nshm_modules: Vec<(String, String)>,
    /// The `"sideEffects"` rules of the app's TSX nshm (`nsh.lock` / `nsh.json`,
    /// [`crate::nshm::side_effects`]): normalized root directory and setting.
    nshm_side_effects: Vec<(String, crate::nshm::SideEffects)>,
    /// Hybrid native+TSX modules: specifiers served by both a native UI set
    /// (`modules`) and a TSX `nshm` export entry.
    hybrids: std::collections::BTreeMap<String, plugin::HybridModule>,
}

impl ResolveSetup {
    fn read(dir: &std::path::Path) -> Result<Self, BundleError> {
        let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
            return Ok(Self::default());
        };
        let config: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
        let Some(resolve) = config.get("resolve") else {
            return Ok(Self::default());
        };
        // What this NSH cannot read (a newer NSH's, or a typo) is left
        // out, the rest applies.
        let mut ignored = Vec::new();
        let mut setup = Self::default();
        let Some(resolve) = resolve.as_object() else {
            warn_ignored("resolve", &["expected an object".to_owned()]);
            return Ok(setup);
        };
        for (key, value) in resolve {
            match key.as_str() {
                "conditions" => {
                    match value
                        .as_array()
                        .and_then(|a| a.iter().map(|c| c.as_str().map(str::to_owned)).collect())
                    {
                        Some(list) => setup.conditions = Some(list),
                        None => ignored.push("conditions: expected an array of strings".into()),
                    }
                }
                "alias" => {
                    let Some(map) = value.as_object() else {
                        ignored.push("alias: expected an object".into());
                        continue;
                    };
                    let alias_base = bundler_path(dir);
                    for (from, to) in map {
                        let to = match to {
                            serde_json::Value::Bool(false) => None,
                            // Paths are relative to `nsh.json`.
                            serde_json::Value::String(to)
                                if to.starts_with("./") || to.starts_with("../") =>
                            {
                                Some(alias_base.join(to).to_string_lossy().into_owned())
                            }
                            serde_json::Value::String(to) => Some(to.clone()),
                            _ => {
                                ignored.push(format!(
                                    "alias: `{from}`: expected a path, a module or false"
                                ));
                                continue;
                            }
                        };
                        setup.alias.push((from.clone(), vec![to]));
                    }
                }
                other => ignored.push(format!("unknown key `{other}`")),
            }
        }
        warn_ignored("resolve", &ignored);
        Ok(setup)
    }

    /// The TSX the app's nshm export (`nsh.lock` and Cargo-linked nshm crates,
    /// [`crate::nshm`]), imported by their specifiers as the app's own modules
    /// are; an alias of `nsh.json` `"resolve"` wins. When a specifier also
    /// matches a native UI set in `modules`, it is registered in `self.hybrids`
    /// instead of `self.alias` so `NshPlugin` merges both under one specifier.
    fn with_nshm(
        mut self,
        dir: &std::path::Path,
        modules: &compile::NativeModules,
    ) -> Result<Self, BundleError> {
        for (specifier, file) in crate::nshm::exports(dir).map_err(BundleError::other)? {
            if self.alias.iter().any(|(from, _)| *from == specifier) {
                continue;
            }
            if modules.contains(&specifier) {
                let entry = dunce::canonicalize(&file).unwrap_or(file);
                let entry_specifier = bundler_path(&entry).to_string_lossy().into_owned();
                let source_dir = plugin::normalize_hybrid_path(
                    &entry.parent().unwrap_or(&entry).to_string_lossy(),
                );
                let native_exports = modules.native_exports(&specifier).to_vec();
                self.hybrids.insert(
                    specifier,
                    plugin::HybridModule {
                        entry,
                        entry_specifier,
                        source_dir,
                        native_exports,
                    },
                );
                continue;
            }
            self.alias.push((
                specifier,
                vec![Some(bundler_path(&file).to_string_lossy().into_owned())],
            ));
        }
        self.nshm_modules = crate::nshm::modules(dir).map_err(BundleError::other)?;
        for (pkg_dir, se) in crate::nshm::side_effects(dir).map_err(BundleError::other)? {
            let canonical = dunce::canonicalize(&pkg_dir).unwrap_or(pkg_dir);
            let root = normalize_side_effects_path(&bundler_path(&canonical).to_string_lossy());
            self.nshm_side_effects.push((root, se));
        }
        Ok(self)
    }

    /// Rolldown `module_side_effects` callback honoring `"sideEffects"` from
    /// installed/path TSX nshm manifests during release bundling, falling back
    /// to Rolldown's default analysis (`None`) for all other modules.
    fn module_side_effects(&self) -> Option<rolldown_common::ModuleSideEffects> {
        if self.nshm_side_effects.is_empty() {
            return None;
        }
        let entries = Arc::new(self.nshm_side_effects.clone());
        Some(rolldown_common::ModuleSideEffects::Function(Arc::new(
            move |id: &str, is_external: bool| {
                let result = if is_external {
                    None
                } else {
                    let norm = normalize_side_effects_path(id);
                    entries.iter().find_map(|(root, se)| {
                        let rel = strip_dir_prefix(&norm, root)?;
                        se.matches_relative(rel)
                    })
                };
                Box::pin(async move { Ok(result) })
            },
        )))
    }

    /// The Rust modules of the app's nshm this build's hosts do not serve
    /// (`modules`, from its UI sets) and no alias stands in for, by
    /// specifier, with their package: the target leaves them out.
    fn left_out(
        &self,
        modules: &compile::NativeModules,
    ) -> std::collections::BTreeMap<String, String> {
        self.nshm_modules
            .iter()
            .filter(|(_, specifier)| {
                !modules.contains(specifier)
                    && !self.alias.iter().any(|(from, _)| from == specifier)
            })
            .map(|(package, specifier)| (specifier.clone(), package.clone()))
            .collect()
    }

    /// Sets `options`' platform and resolution (`production`: the value of
    /// `process.env.NODE_ENV`, as rolldown sets it for the browser).
    fn apply(&self, options: &mut BundlerOptions, production: bool) {
        // npm packages resolve their browser builds by default: the runtime
        // has the web APIs (fetch, streams, ...), not Node's.
        let browser = self
            .conditions
            .as_ref()
            .is_none_or(|c| c.iter().any(|c| c == "browser"));
        options.platform = Some(if browser {
            Platform::Browser
        } else {
            Platform::Neutral
        });
        let mut resolve = rolldown_common::ResolveOptions::default();
        if let Some(conditions) = &self.conditions {
            // `module` as rolldown's default conditions have it.
            let mut names = conditions.clone();
            names.push("module".into());
            resolve.condition_names = Some(names);
        }
        if !browser {
            // What the browser platform has besides its condition and the
            // `browser` field.
            resolve.main_fields = Some(vec!["module".into(), "main".into()]);
            let env = if production {
                "'production'"
            } else {
                "'development'"
            };
            options.define = Some(
                [("process.env.NODE_ENV".to_owned(), env.to_owned())]
                    .into_iter()
                    .collect(),
            );
            options.optimization = Some(rolldown_common::OptimizationOption {
                pife_for_module_wrappers: Some(true),
                ..Default::default()
            });
        }
        if !self.alias.is_empty() {
            resolve.alias = Some(self.alias.clone());
        }
        options.resolve = Some(resolve);
        // tsconfig.json is the type checker's: its `paths` lead to `.nsh/types`'
        // declarations and it extends `.nsh/tsconfig.json`, which may not be
        // written yet. Aliases come from nsh.json, the JSX transform is nsh's.
        options.tsconfig = Some(rolldown_common::TsConfig::Auto(false));
    }
}

/// Production/release tree-shaking aggressiveness from `nsh.json` `"build.treeshake"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TreeshakeMode {
    /// Rolldown's default tree-shaking (`"recommended"` or `true`).
    #[default]
    Recommended,
    /// Aggressive tree-shaking (`"smallest"`): strips unused property reads,
    /// property writes, and unknown globals while preserving side-effect imports.
    Smallest,
    /// Tree-shaking disabled (`"off"` or `false`).
    Off,
}

impl TreeshakeMode {
    fn to_rolldown(
        self,
        module_side_effects: Option<rolldown_common::ModuleSideEffects>,
    ) -> rolldown_common::TreeshakeOptions {
        match self {
            TreeshakeMode::Recommended => match module_side_effects {
                Some(module_side_effects) => {
                    rolldown_common::TreeshakeOptions::Option(rolldown_common::InnerOptions {
                        module_side_effects,
                        ..Default::default()
                    })
                }
                None => rolldown_common::TreeshakeOptions::Boolean(true),
            },
            TreeshakeMode::Smallest => {
                rolldown_common::TreeshakeOptions::Option(rolldown_common::InnerOptions {
                    // Keep `module_side_effects: true` (analyze source) by default so
                    // prologue side-effect imports (`virtual:nsh-app`,
                    // `virtual:nsh-i18n`) are never dropped, while honoring nshm
                    // `"sideEffects"` declarations when present.
                    module_side_effects: module_side_effects
                        .unwrap_or(rolldown_common::ModuleSideEffects::Boolean(true)),
                    annotations: Some(true),
                    unknown_global_side_effects: Some(false),
                    property_read_side_effects: Some(
                        rolldown_common::PropertyReadSideEffects::False,
                    ),
                    property_write_side_effects: Some(
                        rolldown_common::PropertyWriteSideEffects::False,
                    ),
                    invalid_import_side_effects: Some(false),
                    ..Default::default()
                })
            }
            TreeshakeMode::Off => rolldown_common::TreeshakeOptions::Boolean(false),
        }
    }
}

/// Bundler settings from `nsh.json`'s optional `"build"` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildSetup {
    treeshake: TreeshakeMode,
    minify: bool,
    strict_design_isolation: bool,
}

/// The Tailwind theme classes are checked against: `nsh.json`'s `"tailwind"`
/// (the default without one), as [`tailwind_setup`] reads it, without its
/// warnings.
pub(crate) fn class_theme(dir: &std::path::Path) -> Result<nsh_core::tailwind::Theme, BundleError> {
    let mut theme = nsh_core::tailwind::Theme::default();
    if let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) {
        let config: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
        if let Some(tailwind) = config.get("tailwind") {
            theme = nsh_core::tailwind::Theme::from_json_lenient(&tailwind.to_string())
                .map_err(|e| BundleError::other(format!("nsh.json: tailwind: {e}")))?
                .0;
        }
    }
    Ok(theme)
}

impl Default for BuildSetup {
    fn default() -> Self {
        Self {
            treeshake: TreeshakeMode::Recommended,
            minify: true,
            strict_design_isolation: true,
        }
    }
}

impl BuildSetup {
    fn read(dir: &std::path::Path) -> Result<Self, BundleError> {
        let Ok(text) = crate::app_dir::read(&dir.join("nsh.json")) else {
            return Ok(Self::default());
        };
        let config: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
        let Some(build) = config.get("build") else {
            return Ok(Self::default());
        };
        // `"build": 1` is the integer build number used by `appInfo()` and packagers.
        if build.is_number() {
            return Ok(Self::default());
        }
        let mut ignored = Vec::new();
        let mut setup = Self::default();
        let Some(build) = build.as_object() else {
            warn_ignored("build", &["expected an object".to_owned()]);
            return Ok(setup);
        };
        for (key, value) in build {
            match key.as_str() {
                "treeshake" => match value {
                    serde_json::Value::String(mode) => match mode.as_str() {
                        "recommended" => setup.treeshake = TreeshakeMode::Recommended,
                        "smallest" => setup.treeshake = TreeshakeMode::Smallest,
                        "off" => setup.treeshake = TreeshakeMode::Off,
                        other => ignored.push(format!(
                            "treeshake: {other:?} is not \"recommended\", \"smallest\" or \"off\""
                        )),
                    },
                    serde_json::Value::Bool(true) => setup.treeshake = TreeshakeMode::Recommended,
                    serde_json::Value::Bool(false) => setup.treeshake = TreeshakeMode::Off,
                    _ => ignored.push(
                        "treeshake: expected \"recommended\", \"smallest\", \"off\" or a boolean"
                            .into(),
                    ),
                },
                "minify" => match value.as_bool() {
                    Some(b) => setup.minify = b,
                    None => ignored.push("minify: expected a boolean".into()),
                },
                "strictDesignIsolation" => match value.as_bool() {
                    Some(b) => setup.strict_design_isolation = b,
                    None => ignored.push("strictDesignIsolation: expected a boolean".into()),
                },
                other => ignored.push(format!("unknown key `{other}`")),
            }
        }
        warn_ignored("build", &ignored);
        Ok(setup)
    }
}

/// Normalizes a filesystem path or Rolldown module id for `"sideEffects"`
/// prefix matching across Windows, macOS, and Linux.
fn normalize_side_effects_path(path: &str) -> String {
    let trimmed = path.strip_prefix(r"\\?\").unwrap_or(path);
    let no_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let slashed = no_query.replace('\\', "/");
    slashed.trim_end_matches('/').to_owned()
}

/// Strips `root` + `'/'` from `path` (case-insensitively on Windows),
/// preserving the relative path's original casing.
fn strip_dir_prefix<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let rest = if cfg!(windows) {
        let prefix = path.get(..root.len())?;
        if !prefix.eq_ignore_ascii_case(root) {
            return None;
        }
        &path[root.len()..]
    } else {
        path.strip_prefix(root)?
    };
    rest.strip_prefix('/')
}

/// The `"tailwind"`, `"appearance"` and `"statusBar"` of the `nsh.json` in
/// the app directory ([`app_dir`]), checked, and the app's information
/// (`development`: a development build; [`app_json`]).
pub(crate) fn tailwind_setup(
    dir: &std::path::Path,
    development: bool,
    info: &AppInfo,
    _ui_sets: &[nsh_core::element::description::SetDescription],
) -> Result<Arc<plugin::ThemeSetup>, BundleError> {
    let mut setup = plugin::ThemeSetup::default();
    let path = dir.join("nsh.json");
    let Ok(text) = crate::app_dir::read(&path) else {
        setup.i18n = i18n_json(dir, None)?;
        setup.app = app_json(&serde_json::Value::Null, development, info);
        return Ok(Arc::new(setup));
    };
    let config: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| BundleError::other(format!("nsh.json: {e}")))?;
    setup.app = app_json(&config, development, info);
    if let Some(tailwind) = config.get("tailwind") {
        let json = tailwind.to_string();
        let ignored;
        (setup.theme, ignored) = nsh_core::tailwind::Theme::from_json_lenient(&json)
            .map_err(|e| BundleError::other(format!("nsh.json: tailwind: {e}")))?;
        warn_ignored("tailwind", &ignored);
        setup.json = Some(json);
    }
    if let Some(appearance) = config.get("appearance") {
        setup.appearance = match appearance.as_str() {
            Some("light") => Some("light"),
            Some("dark") => Some("dark"),
            Some("system") => None,
            // A newer NSH's (or a typo): the system's.
            _ => {
                warn_ignored(
                    "appearance",
                    &[format!(
                        "{appearance} is not \"light\", \"dark\" or \"system\""
                    )],
                );
                None
            }
        };
    }
    if let Some(status_bar) = config.get("statusBar") {
        let (_, ignored) = nsh_core::StatusBarSetting::from_json_lenient(status_bar);
        warn_ignored("statusBar", &ignored);
        setup.status_bar = Some(status_bar.to_string());
    }
    setup.i18n = i18n_json(dir, Some(&config))?;
    Ok(Arc::new(setup))
}

/// What `appInfo()` reports, as JSON: `nsh.json`'s `"id"`, `"name"`,
/// `"version"` and `"build"` (`info`'s where it gives them; `null` where
/// neither does) and whether this is a development build.
fn app_json(config: &serde_json::Value, development: bool, info: &AppInfo) -> String {
    let text = |key: &str| config.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    serde_json::json!({
        "id": info.id.clone().or_else(|| text("id")),
        "name": info.name.clone().or_else(|| text("name")),
        "version": info.version.clone().or_else(|| text("version")),
        "build": info.build.or_else(|| config.get("build").and_then(|v| v.as_u64())),
        "development": development,
    })
    .to_string()
}

/// The app's translations (`locales/`), the language data of the
/// languages `nsh.json` `"locales"` lists (or, without it, of the
/// translations' languages) and the rules of the time zones its
/// `"timeZones"` lists, as the runtime takes them; `None` when it has none
/// of them.
pub fn i18n_json(
    dir: &std::path::Path,
    config: Option<&serde_json::Value>,
) -> Result<Option<String>, BundleError> {
    let translations = nsh_i18n::read_translations(dir).map_err(BundleError::other)?;
    let locales = match config.and_then(|c| c.get("locales")) {
        None => None,
        Some(serde_json::Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(|item| match item.as_str() {
                    Some(locale) => Some(locale.to_owned()),
                    None => {
                        warn_ignored("locales", &[format!("{item} is not a language tag")]);
                        None
                    }
                })
                .collect::<Vec<_>>(),
        ),
        Some(other) => {
            warn_ignored(
                "locales",
                &[format!("{other} is not a list of language tags")],
            );
            None
        }
    };
    let time_zones = match config.and_then(|c| c.get("timeZones")) {
        None => Vec::new(),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item.as_str() {
                Some(zone) => Some(zone.to_owned()),
                None => {
                    warn_ignored("timeZones", &[format!("{item} is not a time zone's name")]);
                    None
                }
            })
            .collect(),
        Some(other) => {
            warn_ignored(
                "timeZones",
                &[format!("{other} is not a list of time zone names")],
            );
            Vec::new()
        }
    };
    Ok(nsh_i18n::bundle_json(
        &translations,
        locales.as_deref(),
        &time_zones,
        |warning| log::warn!(target: "nsh::build", "nsh.json: {warning}"),
    ))
}

/// Warns of what this NSH left out of `nsh.json`'s `section` (an unknown
/// key, a value of a form it does not know).
fn warn_ignored(section: &str, ignored: &[String]) {
    for what in ignored {
        log::warn!(
            target: "nsh::build",
            "nsh.json: {section}: {what}, ignored (one of a newer NSH, or a typo)"
        );
    }
}

/// Bundles an app, blocking the current thread.
pub fn bundle(options: &BundleOptions) -> Result<Bundle, BundleError> {
    bundle_blocking(options, None)
}

/// Instruments sources below the canonical `root` for `nsh test`.
#[doc(hidden)]
pub fn bundle_with_coverage(
    options: &BundleOptions,
    root: &std::path::Path,
) -> Result<Bundle, BundleError> {
    bundle_blocking(options, Some(root))
}

fn bundle_blocking(
    options: &BundleOptions,
    coverage_root: Option<&std::path::Path>,
) -> Result<Bundle, BundleError> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(BundleError::other)?
        .block_on(bundle_impl(options, coverage_root))
}

/// Path spelling passed into Rolldown / `oxc_resolver` (`InputItem.import`,
/// `BundlerOptions.cwd`, and file-path aliases). Keeps NSH's own paths
/// canonical for filesystem ownership checks (`asset_root`, `strip_prefix`),
/// while avoiding verbatim UNC (`\\?\UNC\...`) spellings whose `?` prefix
/// Rolldown and `oxc_resolver` misparse as a query separator once proven to
/// name the same native filesystem target.
fn bundler_path(path: &std::path::Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(candidate) = ordinary_unc_candidate(path)
        && let (Ok(actual), Ok(expected)) = (
            std::fs::canonicalize(&candidate),
            std::fs::canonicalize(path),
        )
        && actual == expected
    {
        return candidate;
    }
    path.to_path_buf()
}

#[cfg(windows)]
fn ordinary_unc_candidate(path: &std::path::Path) -> Option<PathBuf> {
    use std::{
        ffi::OsString,
        path::{Component, Prefix},
    };

    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let Prefix::VerbatimUNC(server, share) = prefix.kind() else {
        return None;
    };
    let mut root = OsString::from(r"\\");
    root.push(server);
    root.push(r"\");
    root.push(share);
    let mut candidate = PathBuf::from(root);
    for component in components {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => candidate.push(name),
            _ => return None,
        }
    }
    Some(candidate)
}

/// Bundles an app.
pub async fn bundle_async(options: &BundleOptions) -> Result<Bundle, BundleError> {
    bundle_impl(options, None).await
}

async fn bundle_impl(
    options: &BundleOptions,
    coverage_root: Option<&std::path::Path>,
) -> Result<Bundle, BundleError> {
    let start = Instant::now();
    if options.extension.is_some() && options.split {
        return Err(BundleError::other(
            "an extension is one module: it is not split into chunks",
        ));
    }
    let entry = dunce::canonicalize(&options.entry).map_err(|e| {
        BundleError::other(format!("entry not found: {}: {e}", options.entry.display()))
    })?;
    let cwd = entry
        .parent()
        .ok_or_else(|| BundleError::other("entry has no parent directory"))?
        .to_path_buf();
    let cwd_for_errors = cwd.clone();
    // Canonical: `cwd` is, and so is each directory above it.
    let app = app_dir_of(options.app_dir.as_deref(), &cwd)?;
    // The `nsh.json` whose theme and translations a change rebuilds with.
    let watch_root = app.clone();
    let mut tailwind = tailwind_setup(&app, options.development, &options.app, &options.ui_sets)?;
    if options.extension.is_some() {
        // Themes, information and translations are the host app's; an
        // extension's own `nsh.json` only checks its classes.
        let setup = Arc::get_mut(&mut tailwind).expect("a new setup");
        setup.app.clear();
        setup.i18n = None;
    }
    let capabilities = capabilities(&app)?;
    let links = app_links(&app)?;
    // The entry's own `nsh.json` (beside it, or the one above that names
    // it), as `app.json`, `nsh run` and `nsh test`'s real-window hosts read
    // it (the CLI's `read_config`): an app a test opens below its app's
    // root starts alike headless and in a window. An entry kept outside
    // its app reads them from the app's directory.
    let config_dir = if options.app_dir.is_some() {
        app.clone()
    } else {
        crate::app_dir::config_dir_of(&entry)
    };
    let main_window = main_window(&config_dir)?;
    let application = application(&config_dir)?;
    let base_modules = compile::NativeModules::new(&options.ui_sets);
    let resolve = ResolveSetup::read(&app)?.with_nshm(&app, &base_modules)?;
    let build = BuildSetup::read(&app)?;
    let modules = Arc::new(if resolve.hybrids.is_empty() {
        base_modules
    } else {
        base_modules.with_hybrids(resolve.hybrids.keys().cloned())
    });
    let hybrids = Arc::new(resolve.hybrids.clone());
    let asset_root = match &options.asset_root_from {
        Some(file) => {
            let file = dunce::canonicalize(file).map_err(|e| {
                BundleError::other(format!("asset root not found: {}: {e}", file.display()))
            })?;
            let dir = if file.is_dir() {
                file
            } else {
                file.parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or(file)
            };
            app_dir(&dir)
        }
        None => app,
    };
    let plugin_error = Arc::new(Mutex::new(None));
    let assets = Arc::new(Mutex::new(Vec::new()));
    let natives = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    let globs = Arc::new(Mutex::new(Vec::new()));
    let entry_import = bundler_path(&entry);
    let bundler_cwd = bundler_path(&cwd);
    let minify = options.minify && build.minify;
    let mut bundler_options = BundlerOptions {
        input: Some(vec![InputItem {
            import: entry_import.to_string_lossy().into_owned(),
            ..Default::default()
        }]),
        cwd: Some(bundler_cwd),
        // Nothing is written; this only makes source map paths relative
        // to the entry directory (`App.tsx`, not `../App.tsx`).
        dir: Some(".".into()),
        // Imports of the native modules stay.
        format: Some(OutputFormat::Esm),
        // ASCII-only output: QuickJS reports stack columns in UTF-8
        // bytes, source maps count UTF-16 units; with non-ASCII text
        // earlier on a minified line they differ and a stack maps to later
        // source. Unminified code keeps its text, its lines stay right.
        minify: Some(if minify {
            RawMinifyOptions::Object(RawMinifyOptionsDetailed {
                mangle: Some(Default::default()),
                mangle_properties: None,
                compress: Some(Default::default()),
                remove_whitespace: true,
                ascii_only: true,
            })
        } else {
            RawMinifyOptions::Bool(false)
        }),
        treeshake: build.treeshake.to_rolldown(resolve.module_side_effects()),
        // Kept out of the code; used to symbolicate stack traces.
        sourcemap: Some(SourceMapType::Hidden),
        // Split: the entry is the module every chunk imports as
        // `./bundle.js`, chunks keep their names (packagers add
        // digests). Else dynamic imports are inlined.
        entry_filenames: options
            .split
            .then(|| ChunkFilenamesOutputOption::String(nsh_core::js::ENTRY_CHUNK.into())),
        chunk_filenames: options
            .split
            .then(|| ChunkFilenamesOutputOption::String("[name].js".into())),
        code_splitting: (!options.split).then_some(CodeSplittingMode::Bool(false)),
        ..Default::default()
    };
    resolve.apply(&mut bundler_options, options.minify);
    if let Some(context) = &options.context {
        let defines = context.define_constants();
        if !defines.is_empty() {
            bundler_options
                .define
                .get_or_insert_with(Default::default)
                .extend(defines);
        }
    }
    let nshm_assets = crate::nshm::assets(&watch_root).map_err(BundleError::other)?;
    let set_assets = Arc::new(
        plugin::set_assets::SetAssets::new_with_nshm(
            &options.ui_sets,
            &nshm_assets,
            options.context.as_ref(),
        )
        .map_err(BundleError::other)?,
    );
    let mut bundler = Bundler::with_plugins(
        bundler_options,
        vec![Pluginable::new_shared(plugin::NshPlugin {
            split: options.split,
            root: cwd_for_errors,
            bundler_asset_root: bundler_path(&asset_root),
            asset_root: asset_root.clone(),
            error: plugin_error.clone(),
            assets: assets.clone(),
            hot: false,
            coverage: coverage_root.map(|root| crate::coverage::Modules {
                root: bundler_path(root),
                sources: Mutex::default(),
            }),
            tailwind,
            entry: entry.clone(),
            entry_import,
            natives: natives.clone(),
            preloads: None,
            left_out: Arc::new(resolve.left_out(&modules)),
            aliased: Arc::new(resolve.alias.iter().map(|(from, _)| from.clone()).collect()),
            modules,
            hybrids,
            names: Default::default(),
            globs: globs.clone(),
            set_assets,
            transform_cache: None,
            allow_design_modules: options.allow_design_modules,
            strict_design_isolation: build.strict_design_isolation,
            asset_prefix: options
                .extension
                .as_ref()
                .map(|id| format!("ext/{id}/"))
                .unwrap_or_default(),
        })],
    )
    .map_err(|e| BundleError::new(e.into_vec()))?;
    let output = bundler.generate().await.map_err(|e| {
        // Prefer our own compile error (clean code frame) over rolldown's
        // wrapped report of it.
        match plugin_error.lock().expect("error lock").take() {
            Some(message) => BundleError::other(message),
            None => BundleError::new(e.into_vec()),
        }
    })?;
    BundleError::unresolved(output.warnings, options.extension.is_some())?;
    let mut entry_chunk = None;
    let mut chunks = Vec::new();
    for asset in output.assets {
        let Output::Chunk(chunk) = asset else {
            continue;
        };
        let map = chunk.map.as_ref().map(|m| m.to_json_string());
        if chunk.is_entry
            && options.extension.is_some()
            && !chunk.exports.iter().any(|e| e == "default")
        {
            return Err(BundleError::other(format!(
                "{}: an extension's entry exports its `activate` as its default export \
                 (`export default function activate(host) {{ ... }}`)",
                entry.display()
            )));
        }
        if chunk.is_entry {
            entry_chunk = Some((
                chunk.code.clone(),
                map,
                chunk_imports(chunk.imports.iter().map(|i| i.as_str()), &chunk.filename),
            ));
        } else {
            chunks.push(Chunk {
                id: chunk.filename.to_string(),
                code: chunk.code.clone(),
                source_map: map,
                imports: chunk_imports(chunk.imports.iter().map(|i| i.as_str()), &chunk.filename),
            });
        }
    }
    let (code, source_map, imports) =
        entry_chunk.ok_or_else(|| BundleError::other("bundle produced no entry chunk"))?;
    chunks.sort_by(|a, b| a.id.cmp(&b.id));
    let entry_imports = entry_dependencies(imports, &chunks);
    // Each one is inside: the plugin named it, or failed the build.
    let mut assets: Vec<PathBuf> = std::mem::take(&mut *assets.lock().expect("assets lock"))
        .into_iter()
        .filter_map(|p| p.strip_prefix(&asset_root).ok().map(PathBuf::from))
        .collect();
    assets.sort();
    assets.dedup();
    let natives = std::mem::take(&mut *natives.lock().expect("natives lock"));
    let codes = || std::iter::once(code.as_str()).chain(chunks.iter().map(|c| c.code.as_str()));
    if let Some(warning) = ungranted_host(codes(), capabilities.as_ref()) {
        log::warn!(target: "nsh::build", "{warning}");
    }
    let is_native = |specifier: &str| natives.contains(specifier);
    let mut entry_native_use = crate::NativeUse::default();
    if options.validate_output {
        entry_native_use
            .add_checked("bundle.js", &code, is_native)
            .map_err(BundleError::other)?;
    } else {
        entry_native_use.add(&code, is_native);
    }
    let mut native_use = entry_native_use.clone();
    let mut chunk_native_use = std::collections::BTreeMap::new();
    for chunk in &chunks {
        let mut uses = crate::NativeUse::default();
        if options.validate_output {
            uses.add_checked(&chunk.id, &chunk.code, is_native)
                .map_err(BundleError::other)?;
        } else {
            uses.add(&chunk.code, is_native);
        }
        native_use.merge(&uses);
        chunk_native_use.insert(chunk.id.clone(), uses);
    }
    let (glob_dirs, glob_patterns) = searched_globs(&globs, &asset_root);
    let watch_files = watch_files(&bundler, &watch_root, &asset_root, &assets);
    Ok(Bundle {
        code,
        source_map,
        chunks,
        entry_imports,
        assets,
        asset_root,
        watch_files,
        glob_dirs,
        glob_patterns,
        natives: natives.into_iter().collect(),
        native_use,
        entry_native_use,
        chunk_native_use,
        capabilities,
        links,
        main_window,
        application,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

/// The bundler's imported files and the theme read by NSH's setup.
/// Follow static edges only; lazy entry points remain on demand.
fn entry_dependencies(mut pending: Vec<String>, chunks: &[Chunk]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    while let Some(id) = pending.pop() {
        let Some(chunk) = chunks.iter().find(|chunk| chunk.id == id) else {
            continue;
        };
        if seen.insert(id) {
            pending.extend(chunk.imports.iter().cloned());
        }
    }
    seen.into_iter().collect()
}

fn watch_files(
    bundler: &rolldown::Bundler,
    dir: &std::path::Path,
    asset_root: &std::path::Path,
    assets: &[PathBuf],
) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = bundler
        .watch_files()
        .iter()
        .map(|path| PathBuf::from(path.key().as_str()))
        .filter(|path| path.is_file())
        .map(|path| dunce::canonicalize(&path).unwrap_or(path))
        .collect();
    // Assets handled by `NshPlugin::load` (images and their density variants,
    // fonts, audio, video, `?url`) bypass Rolldown's disk reader, so Rolldown
    // does not add them to `bundler.watch_files()`.
    files.extend(
        assets
            .iter()
            .map(|rel| asset_root.join(rel))
            .map(|path| dunce::canonicalize(&path).unwrap_or(path)),
    );
    // The app's `nsh.json` itself, which may be above the entry's directory
    // (`"entry"`) and so outside what the development server watches.
    if let Ok(path) = dunce::canonicalize(dir.join("nsh.json")) {
        files.push(path);
    }
    if let Ok(path) = dunce::canonicalize(dir.join(crate::nshm::LOCK)) {
        files.push(path);
    }
    // The app's translations: a change rebuilds it.
    files.extend(
        nsh_i18n::locale_files(dir)
            .into_iter()
            .map(|path| dunce::canonicalize(&path).unwrap_or(path)),
    );
    files.sort();
    files.dedup();
    files
}

/// The directories the build's `import.meta.glob` patterns searched, each
/// with its pattern once, sorted: those outside the app's directory `app`
/// ([`Bundle::glob_dirs`]), and all of them ([`Bundle::glob_patterns`]).
fn searched_globs(
    globs: &Mutex<Vec<crate::GlobDir>>,
    app: &std::path::Path,
) -> (Vec<crate::GlobDir>, Vec<crate::GlobDir>) {
    let mut all = std::mem::take(&mut *globs.lock().expect("globs lock"));
    all.sort();
    all.dedup();
    let outside = all
        .iter()
        .filter(|glob| !glob.dir.starts_with(app))
        .cloned()
        .collect();
    (outside, all)
}

/// The warning for an app that calls the host's functions (`host.call` /
/// `host.post` on the `host` it imports from `nsh`, in the bundle's
/// `codes`, where native imports stay imports) and grants itself none of
/// them (`capabilities.host`): each call is refused, as the host's
/// functions are never granted by default. An app that only reads
/// `host.params` or listens with `host.on` needs no grant.
fn ungranted_host<'a>(
    codes: impl IntoIterator<Item = &'a str>,
    capabilities: Option<&nsh_core::access::Capabilities>,
) -> Option<String> {
    let imports = codes.into_iter().any(calls_host);
    let granted = capabilities.is_some_and(|c| !c.host.is_empty());
    (imports && !granted).then(|| {
        "the app calls `host.call` or `host.post` and nsh.json declares no `capabilities.host`: every call is refused \
         (list the host's functions it calls, prefixes ending in `*`, or `true`)"
            .to_owned()
    })
}

/// Whether `code` imports `host` from `nsh` (`import { host } from "nsh"`,
/// renamed or not) and calls its `call` or `post` by the name it imports
/// it as.
fn calls_host(code: &str) -> bool {
    code.match_indices("from \"nsh\"").any(|(at, _)| {
        let head = &code[..at];
        let Some(open) = head.rfind('{') else {
            return false;
        };
        let Some(names) = head[open + 1..].trim_end().strip_suffix('}') else {
            return false;
        };
        names.split(',').any(|n| {
            let mut words = n.split_whitespace();
            if words.next() != Some("host") {
                return false;
            }
            // `host as h` binds `h`.
            let local = match (words.next(), words.next()) {
                (Some("as"), Some(local)) => local,
                _ => "host",
            };
            [".call(", ".post("]
                .iter()
                .any(|m| code.contains(&format!("{local}{m}")))
        })
    })
}

/// The chunks of `imports` (the files a chunk imports statically; native
/// modules are not files), the entry chunk left out.
pub(crate) fn chunk_imports<'a>(imports: impl Iterator<Item = &'a str>, own: &str) -> Vec<String> {
    imports
        .filter(|i| i.ends_with(".js") && *i != nsh_core::js::ENTRY_CHUNK && *i != own)
        .map(str::to_owned)
        .collect()
}

/// A development bundle with hot module replacement: the app's modules,
/// each kept separate so an update can replace just the ones that changed.
#[derive(Debug, Clone)]
pub struct HotBundle {
    modules: Vec<HotModule>,
    /// Module id of the entry.
    entry: String,
    /// All native modules the app imports, for host UI-set validation.
    natives: Vec<String>,
    /// Native namespaces the factories require statically.
    preloads: Vec<String>,
    /// Asset files the app imports (as in [`Bundle::assets`]).
    pub assets: Vec<PathBuf>,
    /// As in [`Bundle::asset_root`].
    pub asset_root: PathBuf,
    /// Source and configuration files read by the build, as absolute paths.
    pub watch_files: Vec<PathBuf>,
    /// As in [`Bundle::glob_dirs`].
    pub glob_dirs: Vec<crate::GlobDir>,
    /// As in [`Bundle::glob_patterns`].
    pub glob_patterns: Vec<crate::GlobDir>,
    /// As in [`Bundle::capabilities`].
    pub capabilities: Option<nsh_core::access::Capabilities>,
    /// As in [`Bundle::links`].
    pub links: nsh_core::url_scheme::AppLinks,
    /// Wall time spent bundling, in milliseconds.
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone)]
struct HotModule {
    /// Chunk file name, e.g. `App.js` (what `require` resolves to).
    id: String,
    code: String,
    map: Option<rolldown_sourcemap::SourceMap>,
    /// Rolldown's runtime helpers: never replaced in place.
    embedded: bool,
    /// Has top-level `await`: its factory is async.
    awaits: bool,
    /// For a module that awaits, itself or through what it imports: the
    /// modules it imports, which the hot runtime evaluates (and waits for)
    /// in order before it runs it.
    waits: Option<Vec<String>>,
}

impl HotModule {
    /// The start of its factory.
    fn factory(&self) -> &'static str {
        if self.awaits {
            "async function (module, exports, require) {"
        } else {
            "function (module, exports, require) {"
        }
    }
}

/// A hot module's CommonJS interop with the native modules it imports,
/// as an ES module's: their default import is the module's own default
/// object (`process.env` reads its getter).
///
/// Rolldown wraps `require` of a module in a `"type": "module"` package in
/// node mode (`__toESM(x, 1)`), whose default is the whole namespace: the
/// natives are real ES modules (`HotBundle::script` marks them
/// `__esModule`), so the flag goes, padded to the same length so that the
/// module's source map still holds.
fn native_default_interop(code: &str, native: impl Fn(&str) -> bool) -> String {
    let mut out = code.to_owned();
    for line in code.lines() {
        let line = line.trim_start();
        let Some(rest) = ["let ", "var ", "const "]
            .iter()
            .find_map(|k| line.strip_prefix(k))
        else {
            continue;
        };
        let Some((name, rest)) = rest.split_once(" = require(\"") else {
            continue;
        };
        let Some(spec) = rest.strip_suffix("\");") else {
            continue;
        };
        if native(spec) {
            out = out.replace(
                &format!("__toESM({name}, 1)"),
                &format!("__toESM({name})   "),
            );
        }
    }
    out
}

/// What a rebuild means for a running development bundle.
#[derive(Debug, Clone)]
pub enum HotPatch {
    /// No module changed.
    Unchanged,
    /// A script that replaces the changed modules in place; it evaluates to
    /// `false` when the update cannot be applied (the host reloads).
    Update {
        /// The script.
        code: String,
        /// Its source map (JSON).
        source_map: Option<String>,
    },
    /// The change needs a full reload.
    Reload,
}

impl HotBundle {
    /// As in [`Bundle::natives`].
    pub fn natives(&self) -> &[String] {
        &self.natives
    }

    /// The whole app as one script, an ES module: the native hot runtime
    /// and the app's static native imports, every module defined, and the
    /// start of the entry.
    pub fn script(&self) -> (String, Option<String>) {
        let mut joiner = rolldown_sourcemap::SourceJoiner::default();
        joiner.enable_sourcemap = true;
        let mut imports = String::from("import \"nsh:hot\";");
        let mut map = String::new();
        for (i, spec) in self.preloads.iter().enumerate() {
            imports.push_str(&format!("import * as __nsh_n{i} from {spec:?};"));
            // CommonJS interop must select the real ESM default object, including its getters.
            map.push_str(&format!("{spec:?}: {{...__nsh_n{i}, __esModule: true}},"));
        }
        joiner.append_source(imports);
        let start = format!("{HOT}.start({:?}, {{{map}}});", self.entry);
        for m in &self.modules {
            let open = format!("{HOT}.define({:?}, {}", m.id, m.factory());
            let close = match &m.waits {
                Some(waits) => format!("}}, {}, {waits:?});", m.embedded),
                None if m.embedded => "}, true);".to_owned(),
                None => "});".to_owned(),
            };
            append_module(&mut joiner, m, &open, &close);
        }
        // An entry that awaits starts once it ran, as an ES module would.
        let start = match self
            .modules
            .iter()
            .any(|m| m.id == self.entry && m.waits.is_some())
        {
            true => format!("await {start}"),
            false => start,
        };
        joiner.append_source(start);
        let (code, map) = joiner.join();
        (code, map.map(|m| m.to_json_string()))
    }

    /// The update from `previous` (what hosts run) to this bundle.
    pub fn patch(&self, previous: &HotBundle) -> HotPatch {
        if self.entry != previous.entry {
            return HotPatch::Reload;
        }
        // The engine installs link claims when it loads the app, not
        // when its code updates in place. Removed claims must disappear too.
        if self.links != previous.links {
            return HotPatch::Reload;
        }
        // A native module the running script did not import.
        if !self.natives.iter().all(|s| previous.natives.contains(s))
            || !self.preloads.iter().all(|s| previous.preloads.contains(s))
        {
            return HotPatch::Reload;
        }
        let old: std::collections::HashMap<&str, &HotModule> = previous
            .modules
            .iter()
            .map(|m| (m.id.as_str(), m))
            .collect();
        let changed: Vec<&HotModule> = self
            .modules
            .iter()
            .filter(|m| old.get(m.id.as_str()).is_none_or(|o| o.code != m.code))
            .collect();
        if changed.is_empty() {
            return HotPatch::Unchanged;
        }
        // The runtime knows what a module waits for from its definition.
        if changed.iter().any(|m| {
            m.embedded
                || old
                    .get(m.id.as_str())
                    .map_or(m.waits.is_some(), |o| o.waits != m.waits)
        }) {
            return HotPatch::Reload;
        }
        let mut joiner = rolldown_sourcemap::SourceJoiner::default();
        joiner.enable_sourcemap = true;
        joiner.append_source(format!("{HOT}.update({{"));
        for m in changed {
            append_module(
                &mut joiner,
                m,
                &format!("{:?}: {}", m.id, m.factory()),
                "},",
            );
        }
        joiner.append_source("});");
        let (code, map) = joiner.join();
        HotPatch::Update {
            code,
            source_map: map.map(|m| m.to_json_string()),
        }
    }
}

/// Name of the hot runtime's global (`nsh-js` `hot.rs`).
const HOT: &str = "__nsh_hot";

/// Appends a module's code between `open` and `close` (each on its own
/// line, so the module's own lines keep their source map).
fn append_module(
    joiner: &mut rolldown_sourcemap::SourceJoiner<'_>,
    m: &HotModule,
    open: &str,
    close: &str,
) {
    joiner.append_source(open.to_owned());
    match &m.map {
        Some(map) => joiner.append_source(rolldown_sourcemap::SourceMapSource::new(
            m.code.clone(),
            map.clone(),
        )),
        None => joiner.append_source(m.code.clone()),
    }
    joiner.append_source(close.to_owned());
}

/// Bundles an app for development with hot module replacement, blocking
/// the current thread (`ui_sets` as in [`BundleOptions::ui_sets`]).
pub fn bundle_hot(
    entry: &std::path::Path,
    ui_sets: &[nsh_core::element::description::SetDescription],
) -> Result<HotBundle, BundleError> {
    bundle_hot_in(entry, None, ui_sets)
}

/// [`bundle_hot`] of an entry kept outside its app, whose directory is
/// `app_dir` (as [`BundleOptions::app_dir`]); `None`: as [`bundle_hot`].
pub fn bundle_hot_in(
    entry: &std::path::Path,
    app_dir: Option<&std::path::Path>,
    ui_sets: &[nsh_core::element::description::SetDescription],
) -> Result<HotBundle, BundleError> {
    bundle_hot_in_with_context(entry, app_dir, ui_sets, None)
}

/// [`bundle_hot_in`] with an explicit [`nsh_core::element::BuildContext`].
pub fn bundle_hot_in_with_context(
    entry: &std::path::Path,
    app_dir: Option<&std::path::Path>,
    ui_sets: &[nsh_core::element::description::SetDescription],
    context: Option<&nsh_core::element::BuildContext>,
) -> Result<HotBundle, BundleError> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(BundleError::other)?
        .block_on(bundle_hot_in_async_with_context(
            entry, app_dir, ui_sets, context,
        ))
}

/// Bundles an app for development with hot module replacement.
pub async fn bundle_hot_async(
    entry: &std::path::Path,
    ui_sets: &[nsh_core::element::description::SetDescription],
) -> Result<HotBundle, BundleError> {
    bundle_hot_in_async_with_context(entry, None, ui_sets, None).await
}

/// [`bundle_hot_async`] of an entry kept outside its app, whose directory
/// is `app_dir` (as [`BundleOptions::app_dir`]).
pub async fn bundle_hot_in_async(
    entry: &std::path::Path,
    app_dir: Option<&std::path::Path>,
    ui_sets: &[nsh_core::element::description::SetDescription],
) -> Result<HotBundle, BundleError> {
    bundle_hot_in_async_with_context(entry, app_dir, ui_sets, None).await
}

/// [`bundle_hot_in_async`] with an explicit [`nsh_core::element::BuildContext`].
pub async fn bundle_hot_in_async_with_context(
    entry: &std::path::Path,
    app_dir: Option<&std::path::Path>,
    ui_sets: &[nsh_core::element::description::SetDescription],
    context: Option<&nsh_core::element::BuildContext>,
) -> Result<HotBundle, BundleError> {
    let (hot, _) = bundle_hot_internal(
        entry, app_dir, ui_sets, context, false, None, None, None, None,
    )
    .await?;
    Ok(hot)
}

/// Bundles an app for development with hot module replacement using explicit [`HotOptions`],
/// blocking the current thread.
pub fn bundle_hot_with_options(options: &HotOptions) -> Result<HotBundle, BundleError> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(BundleError::other)?
        .block_on(bundle_hot_async_with_options(options))
}

/// Bundles an app for development with hot module replacement using explicit [`HotOptions`].
pub async fn bundle_hot_async_with_options(options: &HotOptions) -> Result<HotBundle, BundleError> {
    let (hot, _) = bundle_hot_internal(
        &options.entry,
        options.app_dir.as_deref(),
        &options.ui_sets,
        options.context.as_ref(),
        options.allow_design_modules,
        None,
        None,
        None,
        None,
    )
    .await?;
    Ok(hot)
}

/// Diagnostics from the most recent [`HotCache::bundle`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HotBuildStats {
    /// Modules served directly from the per-module transform cache.
    pub cache_hits: usize,
    /// Modules freshly parsed and transformed via `oxc`.
    pub retransformed: usize,
    /// True when the single-module fast path bypassed full graph relinking.
    pub single_module_fast_path: bool,
    /// True when config/theme/export-graph changes triggered a full rebuild.
    pub full_rebuild: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    exists: bool,
    len: u64,
    hash: u64,
}

fn fingerprint_file(path: &std::path::Path) -> FileFingerprint {
    match std::fs::read(path) {
        Ok(bytes) => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            FileFingerprint {
                exists: true,
                len: bytes.len() as u64,
                hash: h.finish(),
            }
        }
        Err(_) => FileFingerprint {
            exists: false,
            len: 0,
            hash: 0,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigStamp {
    entry: PathBuf,
    app_dir: PathBuf,
    ui_set_specifiers: Vec<String>,
    context_defines: Vec<(String, String)>,
    allow_design_modules: bool,
    files: Vec<(PathBuf, FileFingerprint)>,
}

fn compute_config_stamp(
    entry: &std::path::Path,
    app: &std::path::Path,
    ui_sets: &[nsh_core::element::description::SetDescription],
    context: Option<&nsh_core::element::BuildContext>,
    allow_design_modules: bool,
) -> ConfigStamp {
    let mut tracked = vec![app.join("nsh.json"), app.join("nsh.lock")];
    tracked.extend(nsh_i18n::locale_files(app));
    tracked.sort();
    tracked.dedup();
    let files = tracked
        .into_iter()
        .map(|p| {
            let fp = fingerprint_file(&p);
            (p, fp)
        })
        .collect();
    let mut context_defines: Vec<(String, String)> = context
        .map(|c| c.define_constants().into_iter().collect())
        .unwrap_or_default();
    context_defines.sort();
    ConfigStamp {
        entry: entry.to_path_buf(),
        app_dir: app.to_path_buf(),
        ui_set_specifiers: ui_sets.iter().map(|s| s.specifier.clone()).collect(),
        context_defines,
        allow_design_modules,
        files,
    }
}

struct CachedAppSetup {
    tailwind: Arc<plugin::ThemeSetup>,
    capabilities: Option<nsh_core::access::Capabilities>,
    links: nsh_core::url_scheme::AppLinks,
    resolve: ResolveSetup,
    modules: Arc<compile::NativeModules>,
    hybrids: Arc<std::collections::BTreeMap<String, plugin::HybridModule>>,
    build: BuildSetup,
    set_assets: Arc<plugin::set_assets::SetAssets>,
}

/// Persistent incremental HMR cache held by `nsh-cli`'s dev session across
/// hot rebuilds.
///
/// Reuses the Tokio runtime, native-module export table, parsed config/theme,
/// and per-module `oxc` transforms. On single-file `.tsx`/`.ts` edits that do
/// not alter the module's import/export graph, re-transforms and re-links only
/// the edited module; falls back to a full (still transform-cached) rebuild on
/// export-graph, import-graph, config, or theme changes.
pub struct HotCache {
    runtime: tokio::runtime::Runtime,
    native_key: Vec<String>,
    native_modules: Option<Arc<compile::NativeModules>>,
    config_stamp: Option<ConfigStamp>,
    app_setup: Option<CachedAppSetup>,
    transform_cache: Arc<Mutex<plugin::TransformCache>>,
    previous: Option<HotBundle>,
    /// Canonical source path -> chunk id in `previous` (for single-module chunks).
    path_to_chunk: std::collections::HashMap<PathBuf, String>,
    last_stats: HotBuildStats,
}

impl HotCache {
    /// Creates an empty incremental HMR cache with a reusable single-threaded
    /// Tokio runtime.
    pub fn new() -> Result<Self, BundleError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(BundleError::other)?;
        Ok(Self {
            runtime,
            native_key: Vec::new(),
            native_modules: None,
            config_stamp: None,
            app_setup: None,
            transform_cache: Arc::new(Mutex::new(plugin::TransformCache::default())),
            previous: None,
            path_to_chunk: std::collections::HashMap::new(),
            last_stats: HotBuildStats::default(),
        })
    }

    /// Diagnostics from the most recent [`Self::bundle`] call.
    pub fn last_stats(&self) -> HotBuildStats {
        self.last_stats
    }

    /// Clears all cached module transforms and previous bundle state.
    pub fn invalidate(&mut self) {
        self.config_stamp = None;
        self.app_setup = None;
        self.previous = None;
        self.path_to_chunk.clear();
        self.transform_cache
            .lock()
            .expect("transform cache lock")
            .clear();
    }

    /// Bundles `entry` for hot module replacement, leveraging cached per-module
    /// transforms and (when `changed_files` names a single known non-entry
    /// module whose import/export signature is unchanged) a single-module fast
    /// path that skips relinking untouched modules.
    pub fn bundle(
        &mut self,
        entry: &std::path::Path,
        app_dir: Option<&std::path::Path>,
        ui_sets: &[nsh_core::element::description::SetDescription],
        context: Option<&nsh_core::element::BuildContext>,
        changed_files: &[PathBuf],
    ) -> Result<HotBundle, BundleError> {
        self.bundle_impl(entry, app_dir, ui_sets, context, false, changed_files)
    }

    /// [`Self::bundle`] with explicit [`HotOptions`] (including `allow_design_modules`).
    pub fn bundle_with_options(
        &mut self,
        options: &HotOptions,
        changed_files: &[PathBuf],
    ) -> Result<HotBundle, BundleError> {
        self.bundle_impl(
            &options.entry,
            options.app_dir.as_deref(),
            &options.ui_sets,
            options.context.as_ref(),
            options.allow_design_modules,
            changed_files,
        )
    }

    fn bundle_impl(
        &mut self,
        entry: &std::path::Path,
        app_dir: Option<&std::path::Path>,
        ui_sets: &[nsh_core::element::description::SetDescription],
        context: Option<&nsh_core::element::BuildContext>,
        allow_design_modules: bool,
        changed_files: &[PathBuf],
    ) -> Result<HotBundle, BundleError> {
        let start = Instant::now();
        let entry_canon = dunce::canonicalize(entry).map_err(|e| {
            BundleError::other(format!("entry not found: {}: {e}", entry.display()))
        })?;
        let cwd = entry_canon
            .parent()
            .ok_or_else(|| BundleError::other("entry has no parent directory"))?
            .to_path_buf();
        let app = app_dir_of(app_dir, &cwd)?;
        let cwd_root = if app_dir.is_some() { app.clone() } else { cwd };

        let spec_key: Vec<String> = ui_sets.iter().map(|s| s.specifier.clone()).collect();
        let modules = if self.native_key == spec_key
            && let Some(cached) = &self.native_modules
        {
            cached.clone()
        } else {
            let built = Arc::new(compile::NativeModules::new(ui_sets));
            self.native_key = spec_key;
            self.native_modules = Some(built.clone());
            self.invalidate();
            built
        };

        let stamp =
            compute_config_stamp(&entry_canon, &app, ui_sets, context, allow_design_modules);
        let config_changed = self.config_stamp.as_ref() != Some(&stamp);
        if config_changed {
            self.transform_cache
                .lock()
                .expect("transform cache lock")
                .clear();
            self.previous = None;
            self.path_to_chunk.clear();
            self.app_setup = None;
            self.config_stamp = Some(stamp);
        }

        // Attempt single-module fast path when config is unchanged and exactly
        // one known non-entry source module changed.
        if !config_changed
            && let Some(fast) = self.try_single_module_fast_path(
                &entry_canon,
                &cwd_root,
                context,
                allow_design_modules,
                changed_files,
                start,
            )?
        {
            return Ok(fast);
        }

        // Full Rolldown link (still using our warm `transform_cache`, `modules`,
        // and cached `app_setup` when `config_changed` is false).
        self.transform_cache
            .lock()
            .expect("transform cache lock")
            .reset_build_counters();

        if self.app_setup.is_none() {
            let tailwind = tailwind_setup(&app, true, &AppInfo::default(), ui_sets)?;
            let capabilities = capabilities(&app)?;
            let links = app_links(&app)?;
            let resolve = ResolveSetup::read(&app)?.with_nshm(&app, &modules)?;
            let effective_modules = if resolve.hybrids.is_empty() {
                modules.clone()
            } else {
                Arc::new(modules.with_hybrids(resolve.hybrids.keys().cloned()))
            };
            let hybrids = Arc::new(resolve.hybrids.clone());
            let build = BuildSetup::read(&app)?;
            let nshm_assets = crate::nshm::assets(&app).map_err(BundleError::other)?;
            let set_assets = Arc::new(
                plugin::set_assets::SetAssets::new_with_nshm(ui_sets, &nshm_assets, context)
                    .map_err(BundleError::other)?,
            );
            self.app_setup = Some(CachedAppSetup {
                tailwind,
                capabilities,
                links,
                resolve,
                modules: effective_modules,
                hybrids,
                build,
                set_assets,
            });
        }

        let setup = self.app_setup.as_ref().expect("app setup initialized");
        let (hot, path_to_chunk) = self.runtime.block_on(bundle_hot_internal(
            &entry_canon,
            app_dir,
            ui_sets,
            context,
            allow_design_modules,
            Some(setup.modules.clone()),
            Some(setup),
            Some(self.transform_cache.clone()),
            Some(start),
        ))?;

        let (cache_hits, retransformed) = {
            let cache = self.transform_cache.lock().expect("transform cache lock");
            (cache.hits, cache.misses)
        };
        self.last_stats = HotBuildStats {
            cache_hits,
            retransformed,
            single_module_fast_path: false,
            full_rebuild: true,
        };
        self.path_to_chunk = path_to_chunk;
        self.previous = Some(hot.clone());
        Ok(hot)
    }

    /// Re-transforms and re-links only the single changed module when safe:
    /// same config/theme, non-entry module already in the graph, no globs or
    /// dynamic imports, identical import/export signature, all static imports
    /// resolve to known chunks/natives, and Rolldown emits a single clean CJS
    /// chunk with no embedded runtime helpers.
    fn try_single_module_fast_path(
        &mut self,
        entry: &std::path::Path,
        cwd_root: &std::path::Path,
        context: Option<&nsh_core::element::BuildContext>,
        allow_design_modules: bool,
        changed_files: &[PathBuf],
        start: Instant,
    ) -> Result<Option<HotBundle>, BundleError> {
        let Some(prev_hot) = self.previous.as_ref() else {
            return Ok(None);
        };
        let Some(setup) = self.app_setup.as_ref() else {
            return Ok(None);
        };
        let modules = &setup.modules;
        if changed_files.is_empty() {
            return Ok(None);
        }
        // Collapse duplicate paths pointing to the same canonical file.
        let mut unique: Vec<PathBuf> = Vec::new();
        for p in changed_files {
            let Ok(canon) = dunce::canonicalize(p) else {
                return Ok(None);
            };
            if !unique.contains(&canon) {
                unique.push(canon);
            }
        }
        if unique.len() != 1 {
            return Ok(None);
        }
        let changed_path = &unique[0];
        if changed_path == entry {
            return Ok(None);
        }
        let Some(chunk_id) = self.path_to_chunk.get(changed_path).cloned() else {
            return Ok(None);
        };
        let Some(prev_cached) = self
            .transform_cache
            .lock()
            .expect("transform cache lock")
            .entries
            .get(changed_path)
            .cloned()
        else {
            return Ok(None);
        };
        if prev_cached.uses_glob || prev_cached.signature.has_dynamic_import {
            return Ok(None);
        }
        let Ok(source) = std::fs::read_to_string(changed_path) else {
            return Ok(None);
        };
        let total_cached = self
            .transform_cache
            .lock()
            .expect("transform cache lock")
            .entries
            .len();
        let source_hash = plugin::hash_source(&source);
        if source_hash == prev_cached.source_hash && source.len() == prev_cached.source_len {
            let mut hot = prev_hot.clone();
            hot.elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            self.last_stats = HotBuildStats {
                cache_hits: total_cached,
                retransformed: 0,
                single_module_fast_path: true,
                full_rebuild: false,
            };
            return Ok(Some(hot));
        }

        let source_type = match prev_cached.module_type {
            rolldown::ModuleType::Tsx => oxc::span::SourceType::tsx(),
            rolldown::ModuleType::Jsx => oxc::span::SourceType::jsx(),
            rolldown::ModuleType::Ts => oxc::span::SourceType::ts(),
            _ => oxc::span::SourceType::mjs(),
        };
        let jsx_module = matches!(
            prev_cached.module_type,
            rolldown::ModuleType::Tsx | rolldown::ModuleType::Jsx
        );
        let mut searched = Vec::new();
        let globbed = match crate::glob::expand(
            &source,
            source_type,
            changed_path,
            &prev_hot.asset_root,
            &mut searched,
        ) {
            Ok(globbed) => globbed,
            Err(detail) => {
                if allow_design_modules {
                    self.transform_cache
                        .lock()
                        .expect("transform cache lock")
                        .entries
                        .remove(changed_path);
                    return Ok(None);
                }
                return Err(BundleError::other(format!(
                    "{}\n{detail}",
                    prev_cached.rel
                )));
            }
        };
        if !searched.is_empty() {
            return Ok(None);
        }
        let compiled = match compile::compile_native(
            changed_path,
            source_type,
            globbed.as_deref().unwrap_or(&source),
            prev_cached.prologue.as_deref(),
            compile::Instrumentation::Build {
                hot_key: prev_cached.hot_key.as_deref(),
            },
            Some(&prev_cached.rel),
            modules,
            jsx_module.then_some(&setup.tailwind.theme),
        ) {
            Ok(compiled) => compiled,
            Err(detail) => {
                if allow_design_modules {
                    self.transform_cache
                        .lock()
                        .expect("transform cache lock")
                        .entries
                        .remove(changed_path);
                    return Ok(None);
                }
                return Err(BundleError::other(format!(
                    "{}\n{detail}",
                    prev_cached.rel
                )));
            }
        };
        for u in &compiled.unknown_classes {
            log::warn!(
                target: "nsh::build",
                "{}:{}:{}: unknown class `{}`",
                prev_cached.rel,
                u.line,
                u.column,
                u.class
            );
        }
        for d in &compiled.destructured {
            log::warn!(
                target: "nsh::build",
                "{}:{}:{}: {}",
                prev_cached.rel,
                d.line,
                d.column,
                d.message()
            );
        }

        // Update transform cache immediately so even a fallback full link reuses
        // this freshly transformed module without parsing it twice!
        let sig_unchanged =
            !compiled.signature.has_dynamic_import && compiled.signature == prev_cached.signature;
        {
            let mut cache = self.transform_cache.lock().expect("transform cache lock");
            cache.entries.insert(
                changed_path.clone(),
                plugin::CachedModule {
                    source_hash,
                    source_len: source.len(),
                    module_type: prev_cached.module_type.clone(),
                    hot_key: prev_cached.hot_key.clone(),
                    rel: prev_cached.rel.clone(),
                    prologue: prev_cached.prologue.clone(),
                    code: compiled.code.clone(),
                    map: compiled.map.clone(),
                    signature: compiled.signature.clone(),
                    uses_glob: false,
                },
            );
        }
        if !sig_unchanged {
            return Ok(None);
        }

        // Map every static import specifier to the exact `require(...)` target
        // already used in `prev_hot`. Any unknown/alias/asset import falls back.
        let mut external_map: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let importer_dir = changed_path.parent().unwrap_or(cwd_root);
        for spec in &compiled.signature.imports {
            if let Some(hybrid) = setup.resolve.hybrids.get(spec) {
                if hybrid.contains_importer(changed_path) {
                    external_map.insert(spec.clone(), spec.clone());
                } else {
                    return Ok(None);
                }
            } else if modules.contains(spec) {
                external_map.insert(spec.clone(), spec.clone());
            } else if spec.starts_with("./") || spec.starts_with("../") {
                let Some(target_chunk) =
                    resolve_known_relative(importer_dir, spec, &self.path_to_chunk)
                else {
                    return Ok(None);
                };
                let rel_require = relative_chunk_require(&chunk_id, &target_chunk);
                external_map.insert(spec.clone(), rel_require);
            } else {
                return Ok(None);
            }
        }

        // Link ONLY this single module to CJS with all its known imports externalized.
        let single_plugin = SingleModulePlugin {
            entry_id: changed_path.to_string_lossy().into_owned(),
            code: compiled.code,
            map: compiled.map,
            externals: external_map,
        };
        let mut bundler_options = BundlerOptions {
            input: Some(vec![InputItem {
                import: changed_path.to_string_lossy().into_owned(),
                ..Default::default()
            }]),
            cwd: Some(cwd_root.to_path_buf()),
            dir: Some(".".into()),
            format: Some(OutputFormat::Cjs),
            // Force named CJS exports (`exports.default = ...`, `exports.Foo = ...`):
            // with `OutputExports::Auto` (Rolldown's default), a sole entry chunk that
            // has only `export default` (such as every `*.meta.tsx` file or default-only
            // component module) switches to `module.exports = ...`, breaking `__nsh_hot`'s
            // `exports` forwarding and wiping `module.default` across the running app.
            // Also disable synthetic `__esModule` / `Symbol.toStringTag` headers so
            // single-module entry chunks match `bundle_hot_internal`'s non-entry chunks.
            exports: Some(OutputExports::Named),
            es_module: Some(EsModuleFlag::Never),
            preserve_modules: Some(true),
            treeshake: rolldown_common::TreeshakeOptions::Boolean(false),
            sourcemap: Some(SourceMapType::Hidden),
            ..Default::default()
        };
        setup.resolve.apply(&mut bundler_options, false);
        bundler_options
            .optimization
            .get_or_insert_with(Default::default)
            .inline_const = Some(InlineConstOption::Bool(false));
        if let Some(context) = context {
            let defines = context.define_constants();
            if !defines.is_empty() {
                bundler_options
                    .define
                    .get_or_insert_with(Default::default)
                    .extend(defines);
            }
        }
        let Ok(mut bundler) =
            Bundler::with_plugins(bundler_options, vec![Pluginable::new_shared(single_plugin)])
        else {
            return Ok(None);
        };
        let Ok(output) = self.runtime.block_on(bundler.generate()) else {
            return Ok(None);
        };
        if BundleError::unresolved(output.warnings, false).is_err() {
            return Ok(None);
        }
        let chunks: Vec<_> = output
            .assets
            .into_iter()
            .filter_map(|a| match a {
                Output::Chunk(c) => Some(c),
                _ => None,
            })
            .collect();
        // If Rolldown needed an embedded interop helper (e.g. `__toESM` for a
        // default import of an externalized module), fall back to the full
        // cached build so ESM/CJS interop matches the whole graph identically.
        if chunks.len() != 1 {
            return Ok(None);
        }
        let chunk = &chunks[0];
        let embedded = chunk
            .module_ids
            .iter()
            .any(|m| m.as_str().starts_with('\0'));
        if embedded || chunk.code.contains("__toESM") || chunk.code.contains("module.exports") {
            return Ok(None);
        }

        let mut next_hot = prev_hot.clone();
        let Some(slot) = next_hot.modules.iter_mut().find(|m| m.id == chunk_id) else {
            return Ok(None);
        };
        let (code, awaits) = restore_awaits(&chunk_id, &chunk.code)?;
        // A module that starts or stops awaiting changes what its importers
        // wait for: a full link finds them.
        if awaits != slot.awaits {
            return Ok(None);
        }
        slot.code = code;
        slot.map = chunk.map.clone();
        next_hot.elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        self.previous = Some(next_hot.clone());
        self.last_stats = HotBuildStats {
            cache_hits: total_cached.saturating_sub(1),
            retransformed: 1,
            single_module_fast_path: true,
            full_rebuild: false,
        };
        Ok(Some(next_hot))
    }
}

/// Resolves a relative import specifier (`./Card`, `../utils/fmt`) against
/// `importer_dir` and looks up its chunk id in `path_to_chunk`.
fn resolve_known_relative(
    importer_dir: &std::path::Path,
    spec: &str,
    path_to_chunk: &std::collections::HashMap<PathBuf, String>,
) -> Option<String> {
    let base = importer_dir.join(spec);
    let suffixes = [
        "",
        ".tsx",
        ".ts",
        ".jsx",
        ".js",
        "/index.tsx",
        "/index.ts",
        "/index.jsx",
        "/index.js",
    ];
    for suffix in suffixes {
        let candidate = if suffix.is_empty() {
            base.clone()
        } else {
            PathBuf::from(format!("{}{suffix}", base.to_string_lossy()))
        };
        if let Ok(canon) = dunce::canonicalize(&candidate)
            && let Some(chunk_id) = path_to_chunk.get(&canon)
        {
            return Some(chunk_id.clone());
        }
    }
    None
}

/// Computes the relative POSIX `require(...)` path from chunk `from_chunk`
/// (e.g. `"src/screens/Home.js"`) to `to_chunk` (e.g. `"src/Card.js"` -> `"../Card.js"`).
fn relative_chunk_require(from_chunk: &str, to_chunk: &str) -> String {
    let mut from_parts: Vec<&str> = from_chunk.split('/').collect();
    from_parts.pop(); // drop filename
    let to_parts: Vec<&str> = to_chunk.split('/').collect();
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = vec![".."; from_parts.len() - common];
    rel.extend_from_slice(&to_parts[common..]);
    let joined = rel.join("/");
    if joined.starts_with('.') {
        joined
    } else {
        format!("./{joined}")
    }
}

#[derive(Debug)]
struct SingleModulePlugin {
    entry_id: String,
    code: String,
    map: oxc_sourcemap::SourceMap<'static>,
    externals: std::collections::HashMap<String, String>,
}

impl rolldown::plugin::Plugin for SingleModulePlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "nsh-single-hmr".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
        rolldown::plugin::HookUsage::ResolveId | rolldown::plugin::HookUsage::Load
    }

    async fn resolve_id(
        &self,
        _cx: &rolldown::plugin::PluginContext,
        args: &rolldown::plugin::HookResolveIdArgs<'_>,
    ) -> rolldown::plugin::HookResolveIdReturn {
        if args.importer.is_none() {
            return Ok(Some(rolldown::plugin::HookResolveIdOutput::from_id(
                self.entry_id.clone(),
            )));
        }
        if let Some(target) = self.externals.get(args.specifier) {
            return Ok(Some(rolldown::plugin::HookResolveIdOutput {
                external: Some(true.into()),
                ..rolldown::plugin::HookResolveIdOutput::from_id(target.clone())
            }));
        }
        Ok(None)
    }

    async fn load(
        &self,
        _cx: rolldown::plugin::SharedLoadPluginContext,
        args: &rolldown::plugin::HookLoadArgs<'_>,
    ) -> rolldown::plugin::HookLoadReturn {
        if args.id == self.entry_id {
            return Ok(Some(rolldown::plugin::HookLoadOutput {
                code: self.code.clone().into(),
                map: Some(self.map.clone()),
                module_type: Some(rolldown::ModuleType::Js),
                ..Default::default()
            }));
        }
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
async fn bundle_hot_internal(
    entry: &std::path::Path,
    app_dir: Option<&std::path::Path>,
    ui_sets: &[nsh_core::element::description::SetDescription],
    context: Option<&nsh_core::element::BuildContext>,
    allow_design_modules: bool,
    cached_modules: Option<Arc<compile::NativeModules>>,
    cached_setup: Option<&CachedAppSetup>,
    transform_cache: Option<Arc<Mutex<plugin::TransformCache>>>,
    started_at: Option<Instant>,
) -> Result<(HotBundle, std::collections::HashMap<PathBuf, String>), BundleError> {
    let start = started_at.unwrap_or_else(Instant::now);
    let entry = dunce::canonicalize(entry)
        .map_err(|e| BundleError::other(format!("entry not found: {}: {e}", entry.display())))?;
    let cwd = entry
        .parent()
        .ok_or_else(|| BundleError::other("entry has no parent directory"))?
        .to_path_buf();
    let natives = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    let preloads = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    let plugin_error = Arc::new(Mutex::new(None));
    let assets = Arc::new(Mutex::new(Vec::new()));
    let globs = Arc::new(Mutex::new(Vec::new()));
    let app = app_dir_of(app_dir, &cwd)?;
    // Modules are named from the app's directory when the entry is kept
    // outside it, so that the app's own keep the names they have when its
    // entry is its own (hot updates find them by name).
    let cwd = if app_dir.is_some() { app.clone() } else { cwd };
    let owned_setup = if cached_setup.is_none() {
        let base_modules = cached_modules
            .clone()
            .unwrap_or_else(|| Arc::new(compile::NativeModules::new(ui_sets)));
        let resolve = ResolveSetup::read(&app)?.with_nshm(&app, &base_modules)?;
        let effective_modules = if resolve.hybrids.is_empty() {
            base_modules
        } else {
            Arc::new(base_modules.with_hybrids(resolve.hybrids.keys().cloned()))
        };
        let hybrids = Arc::new(resolve.hybrids.clone());
        Some(CachedAppSetup {
            tailwind: tailwind_setup(&app, true, &AppInfo::default(), ui_sets)?,
            capabilities: capabilities(&app)?,
            links: app_links(&app)?,
            resolve,
            modules: effective_modules,
            hybrids,
            build: BuildSetup::read(&app)?,
            set_assets: Arc::new({
                let nshm_assets = crate::nshm::assets(&app).map_err(BundleError::other)?;
                plugin::set_assets::SetAssets::new_with_nshm(ui_sets, &nshm_assets, context)
                    .map_err(BundleError::other)?
            }),
        })
    } else {
        None
    };
    let setup = cached_setup.or(owned_setup.as_ref()).expect("setup");
    let tailwind = setup.tailwind.clone();
    let capabilities = setup.capabilities.clone();
    let links = setup.links.clone();
    let set_assets = setup.set_assets.clone();
    let modules = setup.modules.clone();
    let hybrids = setup.hybrids.clone();
    let entry_import = bundler_path(&entry);
    let bundler_cwd = bundler_path(&cwd);
    let mut bundler_options = BundlerOptions {
        input: Some(vec![InputItem {
            import: entry_import.to_string_lossy().into_owned(),
            ..Default::default()
        }]),
        cwd: Some(bundler_cwd),
        dir: Some(".".into()),
        // One CommonJS chunk per module: modules can be replaced one by
        // one, and imports are read at use (`dep.name`), so a module run
        // again in place is seen by its importers. Always use named CJS
        // exports (`exports.default`, `exports.Foo`) so `__nsh_hot`'s
        // `exports` forwarding never loses a default-only export.
        format: Some(OutputFormat::Cjs),
        exports: Some(OutputExports::Named),
        es_module: Some(EsModuleFlag::Never),
        preserve_modules: Some(true),
        // An entry kept outside its app: the app's modules are named from
        // its directory, as its own entry names them, not from the folder
        // both share.
        preserve_modules_root: app_dir.map(|_| app.to_string_lossy().into_owned()),
        // With `preserve_modules`, modules outside `preserve_modules_root` are
        // named relative to Rolldown's common input base. When modules span
        // Windows drives (for example a design tool's entry in `%LOCALAPPDATA%`
        // on `C:` and the app plus a sibling library on `D:`), there is no
        // common base across drives, so Rolldown falls back to `cwd` and emits
        // leading `../` segments that its own `[name]` validator rejects. Keep
        // app-internal module names untouched while turning leading `..` and
        // absolute prefixes into safe virtual segments.
        sanitize_filename: Some(SanitizeFilename::Fn(Arc::new(|name| {
            let sanitized = sanitize_hot_chunk_name(name);
            Box::pin(async move { Ok(sanitized) })
        }))),
        // Every statement stays. Rolldown still leaves out the exports
        // no module imports: an edit that starts using one changes the
        // exporting module too, which then runs again.
        treeshake: rolldown_common::TreeshakeOptions::Boolean(false),
        sourcemap: Some(SourceMapType::Hidden),
        ..Default::default()
    };
    setup.resolve.apply(&mut bundler_options, false);
    // Keep exported primitive constants (`export const FOO = "v1"`) as live
    // `dep.FOO` property reads instead of inlining them into importer chunks:
    // otherwise editing a constant on `try_single_module_fast_path` leaves
    // importers stuck on the stale inlined literal.
    bundler_options
        .optimization
        .get_or_insert_with(Default::default)
        .inline_const = Some(InlineConstOption::Bool(false));
    if let Some(context) = context {
        let defines = context.define_constants();
        if !defines.is_empty() {
            bundler_options
                .define
                .get_or_insert_with(Default::default)
                .extend(defines);
        }
    }
    let mut bundler = Bundler::with_plugins(
        bundler_options,
        vec![Pluginable::new_shared(plugin::NshPlugin {
            root: cwd.clone(),
            bundler_asset_root: bundler_path(&app),
            asset_root: app.clone(),
            error: plugin_error.clone(),
            assets: assets.clone(),
            hot: true,
            coverage: None,
            tailwind,
            entry: entry.clone(),
            entry_import,
            natives: natives.clone(),
            preloads: Some(preloads.clone()),
            left_out: Arc::new(setup.resolve.left_out(&modules)),
            aliased: Arc::new(
                setup
                    .resolve
                    .alias
                    .iter()
                    .map(|(from, _)| from.clone())
                    .collect(),
            ),
            modules,
            hybrids,
            split: false,
            names: Default::default(),
            globs: globs.clone(),
            set_assets,
            transform_cache,
            allow_design_modules,
            strict_design_isolation: setup.build.strict_design_isolation,
            asset_prefix: String::new(),
        })],
    )
    .map_err(|e| BundleError::new(e.into_vec()))?;
    let output = bundler.generate().await.map_err(|e| {
        match plugin_error.lock().expect("error lock").take() {
            Some(message) => BundleError::other(message),
            None => BundleError::new(e.into_vec()),
        }
    })?;
    BundleError::unresolved(output.warnings, false)?;
    let mut modules = Vec::new();
    let mut path_to_chunk = std::collections::HashMap::new();
    let mut imports = std::collections::HashMap::new();
    let mut entry_id = None;
    for asset in output.assets {
        let Output::Chunk(chunk) = asset else {
            continue;
        };
        let id = chunk.filename.to_string();
        let embedded = chunk
            .module_ids
            .iter()
            .any(|m| m.as_str().starts_with('\0'));
        if !embedded && chunk.module_ids.len() == 1 {
            let p = PathBuf::from(chunk.module_ids[0].as_str());
            if let Ok(canon) = dunce::canonicalize(&p) {
                path_to_chunk.insert(canon, id.clone());
            }
        }
        if chunk.is_entry {
            entry_id = Some(id.clone());
        }
        let (code, awaits) = restore_awaits(&id, &chunk.code)?;
        let code = {
            let natives = natives.lock().expect("natives lock");
            native_default_interop(&code, |spec| natives.contains(spec))
        };
        let deps = chunk.imports.iter().map(|i| i.to_string());
        imports.insert(
            id.clone(),
            deps.filter(|i| i.ends_with(".js") && *i != id)
                .collect::<Vec<_>>(),
        );
        modules.push(HotModule {
            id,
            awaits,
            code,
            map: chunk.map.clone(),
            embedded,
            waits: None,
        });
    }
    // Modules that await, themselves or through a static import.
    let mut waiting: std::collections::HashSet<String> = modules
        .iter()
        .filter(|m| m.awaits)
        .map(|m| m.id.clone())
        .collect();
    loop {
        let more: Vec<String> = imports
            .iter()
            .filter(|(id, deps)| !waiting.contains(*id) && deps.iter().any(|d| waiting.contains(d)))
            .map(|(id, _)| id.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        waiting.extend(more);
    }
    for m in &mut modules {
        if waiting.contains(&m.id) {
            m.waits = imports.remove(&m.id);
        }
    }
    let mut assets: Vec<PathBuf> = std::mem::take(&mut *assets.lock().expect("assets lock"))
        .into_iter()
        .filter_map(|p| p.strip_prefix(&app).ok().map(PathBuf::from))
        .collect();
    assets.sort();
    assets.dedup();
    let natives = std::mem::take(&mut *natives.lock().expect("natives lock"));
    if let Some(warning) = ungranted_host(
        modules.iter().map(|m| m.code.as_str()),
        capabilities.as_ref(),
    ) {
        log::warn!(target: "nsh::build", "{warning}");
    }
    let (glob_dirs, glob_patterns) = searched_globs(&globs, &app);
    let watch_files = watch_files(&bundler, &app, &app, &assets);
    let hot = HotBundle {
        modules,
        natives: natives.into_iter().collect(),
        preloads: std::mem::take(&mut *preloads.lock().expect("preloads lock"))
            .into_iter()
            .collect(),
        entry: entry_id.ok_or_else(|| BundleError::other("bundle produced no entry chunk"))?,
        assets,
        watch_files,
        asset_root: app,
        glob_dirs,
        glob_patterns,
        capabilities,
        links,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    };
    Ok((hot, path_to_chunk))
}

/// `code`, a development chunk `id`'s, with its top-level `await`s back
/// where the transform put calls in their place (`hot::defer_awaits`), and
/// whether it has any.
fn restore_awaits(id: &str, code: &str) -> Result<(String, bool), BundleError> {
    let marker = format!("{}(", crate::hot::AWAIT);
    let awaits = code.contains(&marker);
    // `((await (x)))`, so it binds as the `await` did (`(await x).y`); the
    // same lengths, so the module's source map still holds.
    let code = code
        .replace(&marker, "((await    (")
        .replace(&format!(", {})", crate::hot::AWAIT_END), ")))            ");
    // A marker left over (rolldown printed the call another way) would be broken JS.
    if code.contains(crate::hot::AWAIT) {
        return Err(BundleError::other(format!(
            "{id}: could not restore a top-level `await` in the development bundle \
             (rolldown printed `{}(…, {})` in an unexpected form)",
            crate::hot::AWAIT,
            crate::hot::AWAIT_END
        )));
    }
    Ok((code, awaits))
}

/// Sanitizes a `preserve_modules` hot-bundle chunk name so Rolldown's
/// `[name]` validator accepts cross-drive and outside-root modules while
/// leaving normal app-relative names (such as `src/App`) unchanged.
fn sanitize_hot_chunk_name(name: &str) -> String {
    let is_invalid = |b: u8| {
        matches!(
            b,
            0x00..=0x1f
                | b'"'
                | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'*'
                | b'+'
                | b','
                | b':'
                | b';'
                | b'<'
                | b'='
                | b'>'
                | b'?'
                | b'['
                | b']'
                | b'^'
                | b'`'
                | b'{'
                | b'|'
                | b'}'
                | 0x7f
        )
    };
    let mut cleaned = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch == '\\' {
            cleaned.push('/');
        } else if u8::try_from(ch).is_ok_and(is_invalid) {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let leading_slash = cleaned.starts_with('/');
    let mut parts: Vec<String> = Vec::new();
    if leading_slash {
        parts.push("_abs_".to_owned());
    }
    for seg in cleaned.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.push("_up_".to_owned());
        } else if parts.is_empty() && seg.starts_with("..") {
            parts.push(format!("_{seg}"));
        } else {
            parts.push(seg.to_owned());
        }
    }
    if parts.is_empty() {
        "_".to_owned()
    } else {
        parts.join("/")
    }
}

#[cfg(all(test, windows))]
mod windows_bundler_path_tests {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::{Component, Path, Prefix},
    };

    use super::*;

    #[test]
    fn ordinary_unc_candidate_preserves_components_without_unicode_conversion() {
        assert_eq!(
            ordinary_unc_candidate(Path::new(r"\\?\UNC\server\share\目录\App.tsx")),
            Some(PathBuf::from(r"\\server\share\目录\App.tsx"))
        );
        let name = OsString::from_wide(&[0xd800, b'.' as u16, b't' as u16, b's' as u16]);
        let mut verbatim = PathBuf::from(r"\\?\UNC\server\share\");
        verbatim.push(&name);
        let mut ordinary = PathBuf::from(r"\\server\share\");
        ordinary.push(name);
        let candidate = ordinary_unc_candidate(&verbatim).unwrap();
        assert_eq!(
            candidate.as_os_str().encode_wide().collect::<Vec<_>>(),
            ordinary.as_os_str().encode_wide().collect::<Vec<_>>()
        );
    }

    #[test]
    fn other_path_namespaces_are_not_rewritten() {
        for path in [
            r"C:\app\App.tsx",
            r"\\?\C:\app\App.tsx",
            r"\\server\share\App.tsx",
            r"\\.\pipe\fixture",
            "/tmp/App.tsx",
        ] {
            assert!(ordinary_unc_candidate(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn bundler_path_retains_the_existing_source_file_identity() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bundle.rs");
        let canonical = dunce::canonicalize(&source).unwrap();
        let import = bundler_path(&canonical);
        assert_eq!(
            std::fs::canonicalize(&import).unwrap(),
            std::fs::canonicalize(&source).unwrap()
        );
        if matches!(canonical.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimUNC(..)))
        {
            assert!(
                matches!(import.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::UNC(..)))
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn apps_calling_the_host_without_a_grant_are_warned() {
        use nsh_core::access::Capabilities;
        let caps = |json| Capabilities::from_json(&serde_json::from_str(json).unwrap()).unwrap();
        let host = ["import { View, host as h } from \"nsh\"; h.call(\"save\", 1);"];
        assert!(
            super::ungranted_host(host, None)
                .unwrap()
                .contains("capabilities.host")
        );
        assert!(super::ungranted_host(host, Some(&caps("{}"))).is_some());
        assert!(super::ungranted_host(host, Some(&caps(r#"{"host": false}"#))).is_some());
        assert!(super::ungranted_host(host, Some(&caps(r#"{"host": ["a"]}"#))).is_none());
        assert!(super::ungranted_host(host, Some(&caps(r#"{"host": true}"#))).is_none());
        assert!(super::ungranted_host(["import { View } from \"nsh\";"], None).is_none());
        // Reading its parameters or listening calls none of its functions.
        let reads = ["import { host } from \"nsh\"; host.params.demo; host.on(\"open\", f);"];
        assert!(super::ungranted_host(reads, None).is_none());
        let posts = ["import { host } from \"nsh\"; host.post(\"ready\");"];
        assert!(super::ungranted_host(posts, None).is_some());
    }

    use super::*;

    /// An app whose screens are imported on demand: the first imports what
    /// only the screens share, the second is also imported by the first.
    fn app(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nsh-split-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = [
            (
                "App.tsx",
                "import { mount, signal, Text, View } from \"nsh\";\n\
                 import { label } from \"./shared\";\n\
                 function App() {\n\
                   const screen = signal<any>(null);\n\
                   const open = (m: any) => screen.set(() => m.default);\n\
                   return <View>\n\
                     <Text onPress={() => import(\"./Screen\").then(open)}>{label(\"home\")}</Text>\n\
                     <Text onPress={() => import(\"./Settings\").then(open)}>settings</Text>\n\
                     {screen() && screen()()}\n\
                   </View>;\n\
                 }\n\
                 mount(App);\n",
            ),
            (
                "Screen.tsx",
                "import { Text } from \"nsh\";\n\
                 import { label } from \"./shared\";\n\
                 import { detail } from \"./detail\";\n\
                 export default function Screen() { return <Text onPress={() => import(\"./Settings\")}>{label(detail)}</Text>; }\n",
            ),
            (
                "Settings.tsx",
                "import { Text } from \"nsh\";\n\
                 import { detail } from \"./detail\";\n\
                 export default function Settings() { return <Text>{detail}</Text>; }\n",
            ),
            (
                "shared.ts",
                "export const label = (s: string) => `[${s}]`;\n",
            ),
            ("detail.ts", "export const detail = \"second screen\";\n"),
        ];
        for (file, code) in files {
            std::fs::write(dir.join(file), code).unwrap();
        }
        dir
    }

    fn bundle_app(dir: &std::path::Path, split: bool) -> Bundle {
        bundle(&BundleOptions {
            entry: dir.join("App.tsx"),
            minify: true,
            split,
            ui_sets: Vec::new(),
            ..Default::default()
        })
        .unwrap()
    }

    /// Minified code is ASCII: QuickJS reports stack columns in bytes,
    /// source maps in UTF-16 units, and they only agree on ASCII.
    #[test]
    fn minified_code_is_ascii() {
        let dir = app("ascii-only");
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, signal, Text, View } from \"nsh\";\n\
             const status = signal(\"点按钮触发错误\");\n\
             const label = `已触发 ${status()} 错误`;\n\
             mount(() => <View><Text>NSH 错误上报测试</Text><Text>{label}</Text></View>);\n",
        )
        .unwrap();
        let bundle = bundle_app(&dir, false);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(bundle.code.is_ascii(), "{}", bundle.code);
    }

    #[test]
    fn hot_bundles_keep_optional_native_imports_deferred() {
        let dir = app("hot-native-imports");
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, Text } from 'nsh';\n\
             function App() { return <Text onPress={() => import('buffer')}>Load</Text>; }\n\
             mount(App);",
        )
        .unwrap();
        let bundle = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let (code, _) = bundle.script();
        assert!(bundle.natives().iter().any(|name| name == "buffer"));
        assert!(code.contains("import(\"buffer\")"), "{code}");
        assert!(!code.contains("from \"buffer\""), "{code}");
        std::fs::write(
            dir.join("App.tsx"),
            "import { Buffer } from 'buffer'; export const bytes = Buffer.from('NSH');",
        )
        .unwrap();
        let eager = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(matches!(eager.patch(&bundle), HotPatch::Reload));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hot_bundles_give_native_default_imports_in_esm_packages() {
        let dir = app("hot-esm-package");
        std::fs::write(dir.join("package.json"), r#"{"type":"module"}"#).unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import process, { platform } from 'process';\n\
             import { Buffer } from 'buffer';\n\
             console.log(process.env, platform, () => import('buffer'), Buffer);",
        )
        .unwrap();
        let bundle = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let (code, _) = bundle.script();
        assert!(
            code.contains("let process = require(\"process\")"),
            "{code}"
        );
        assert!(!code.contains(", 1)"), "{code}");
        assert!(code.contains("__toESM(process)   "), "{code}");
        assert!(code.contains("import(\"buffer\")"), "{code}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_default_interop_leaves_app_modules_in_node_mode() {
        let code = "let process = require(\"process\");\n\
                    process = require_runtime.__toESM(process, 1);\n\
                    let lib = require(\"./lib.js\");\n\
                    lib = require_runtime.__toESM(lib, 1);\n";
        let out = native_default_interop(code, |spec| spec == "process");
        assert_eq!(out.len(), code.len());
        assert!(out.contains("__toESM(process)   ;"), "{out}");
        assert!(out.contains("__toESM(lib, 1);"), "{out}");
    }

    #[test]
    fn hot_bundles_reload_when_url_scheme_claims_change() {
        let dir = single("hot-url-schemes", "console.log('first');\n");
        let entry = dir.join("App.tsx");
        let config = dir.join("nsh.json");
        std::fs::write(&config, r#"{"schemes":["MyApp"]}"#).unwrap();
        let first = bundle_hot(&entry, &[]).unwrap();
        assert_eq!(first.links.schemes(), ["myapp"]);
        let unchanged = bundle_hot(&entry, &[]).unwrap();
        assert!(matches!(unchanged.patch(&first), HotPatch::Unchanged));

        // Ordinary code edits still update in place under the same claims.
        std::fs::write(&entry, "console.log('second');\n").unwrap();
        let edited = bundle_hot(&entry, &[]).unwrap();
        assert!(matches!(edited.patch(&first), HotPatch::Update { .. }));

        // Metadata-only changes need a new core, even without a code edit.
        std::fs::write(&config, r#"{"schemes":["MyApp","Other"]}"#).unwrap();
        let added = bundle_hot(&entry, &[]).unwrap();
        assert_eq!(added.links.schemes(), ["myapp", "other"]);
        assert!(matches!(added.patch(&edited), HotPatch::Reload));

        std::fs::write(&config, r#"{"schemes":["Other"]}"#).unwrap();
        let removed = bundle_hot(&entry, &[]).unwrap();
        assert_eq!(removed.links.schemes(), ["other"]);
        assert!(matches!(removed.patch(&added), HotPatch::Reload));

        std::fs::write(&config, r#"{"schemes":[]}"#).unwrap();
        let cleared = bundle_hot(&entry, &[]).unwrap();
        assert!(cleared.links.schemes().is_empty());
        assert!(matches!(cleared.patch(&removed), HotPatch::Reload));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn entry_dependencies_include_static_cycles_but_leave_lazy_chunks_deferred() {
        let chunk = |id: &str, imports: &[&str]| Chunk {
            id: id.to_owned(),
            code: String::new(),
            source_map: None,
            imports: imports.iter().map(|id| (*id).to_owned()).collect(),
        };
        let chunks = vec![
            chunk("ui.js", &["theme.js"]),
            chunk("theme.js", &["ui.js"]),
            chunk("screen.js", &["ui.js"]),
        ];
        assert_eq!(
            entry_dependencies(vec!["ui.js".into(), "nsh".into()], &chunks),
            vec!["theme.js", "ui.js"]
        );
    }

    #[test]
    fn split_bundles_load_dynamic_imports_as_chunks() {
        let dir = app("chunks");
        let bundle = bundle_app(&dir, true);
        let chunks: Vec<(&str, &[String])> = bundle
            .chunks
            .iter()
            .map(|c| (c.id.as_str(), c.imports.as_slice()))
            .collect();
        let detail = ["detail.js".to_owned()];
        assert_eq!(
            chunks,
            [
                ("Screen.js", &detail[..]),
                ("Settings.js", &detail[..]),
                ("detail.js", &[][..]),
            ]
        );
        // Each import names the chunks it needs.
        let code = &bundle.code;
        assert!(
            code.contains("__nsh_import(`Screen.js`,[`detail.js`])"),
            "{code}"
        );
        assert!(
            code.contains("__nsh_import(`Settings.js`,[`detail.js`])"),
            "{code}"
        );
        assert!(
            !code.replace("__nsh_import(", "").contains("import("),
            "{code}"
        );
        let screen = &bundle.chunks[0];
        assert!(
            screen.code.contains("from\"./bundle.js\""),
            "{}",
            screen.code
        );
        assert!(
            screen
                .code
                .contains("__nsh_import(`Settings.js`,[`detail.js`])"),
            "{}",
            screen.code
        );
        // Source maps still lead to the app's modules.
        let map = oxc_sourcemap::SourceMap::from_json_string(bundle.source_map.as_deref().unwrap())
            .unwrap();
        assert!(map.get_sources().any(|s| s.ends_with("App.tsx")));
        let map = oxc_sourcemap::SourceMap::from_json_string(screen.source_map.as_deref().unwrap())
            .unwrap();
        assert!(map.get_sources().any(|s| s.ends_with("Screen.tsx")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bundles_not_split_hold_what_they_import_dynamically() {
        let dir = app("inline");
        let bundle = bundle_app(&dir, false);
        assert!(bundle.chunks.is_empty());
        assert!(!bundle.code.contains("import("), "{}", bundle.code);
        assert!(!bundle.code.contains("__nsh_import"), "{}", bundle.code);
        assert!(bundle.code.contains("second screen"), "{}", bundle.code);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An app importing `files` (name, contents) as images.
    fn svg_app(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nsh-svg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = String::from("import { Image, mount, View } from \"nsh\";\n");
        for (i, (file, svg)) in files.iter().enumerate() {
            std::fs::write(dir.join(file), svg).unwrap();
            app.push_str(&format!(
                "import a{i} from \"./{file}\";\nconsole.log(JSON.stringify(a{i}));\n"
            ));
        }
        app.push_str("mount(() => <View />);\n");
        std::fs::write(dir.join("App.tsx"), app).unwrap();
        dir
    }

    fn bundle_dev(dir: &std::path::Path) -> Result<Bundle, BundleError> {
        bundle(&BundleOptions {
            entry: dir.join("App.tsx"),
            minify: false,
            split: false,
            ui_sets: Vec::new(),
            ..Default::default()
        })
    }

    #[test]
    fn svg_import_is_sized_in_points() {
        let icon = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 2h20v20z"/></svg>"#;
        let logo = r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="96" viewBox="0 0 48 24"/>"#;
        let odd = r#"<svg xmlns="http://www.w3.org/2000/svg" width="9.6" height="4.8"/>"#;
        let dir = svg_app(
            "size",
            &[("icon.svg", icon), ("logo@2x.svg", logo), ("odd.svg", odd)],
        );
        let bundle = bundle_dev(&dir).unwrap();
        let code: String = bundle.code.split_whitespace().collect();
        assert!(
            code.contains("url:\"asset:/icon.svg\",size:{width:24,height:24}"),
            "{code}"
        );
        // One side and the viewBox's ratio; `@2x` does not apply to SVG.
        assert!(
            code.contains("url:\"asset:/logo@2x.svg\",size:{width:96,height:48}"),
            "{code}"
        );
        // The shortest number of the size they lay out at.
        assert!(
            code.contains("url:\"asset:/odd.svg\",size:{width:9.6,height:4.8}"),
            "{code}"
        );
        assert_eq!(bundle.assets.len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn svg_import_of_an_invalid_svg_fails_naming_it() {
        let dir = svg_app(
            "invalid",
            &[(
                "broken.svg",
                "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect",
            )],
        );
        let error = bundle_dev(&dir).unwrap_err();
        assert!(error.plain.contains("broken.svg"), "{error}");
        assert!(error.plain.contains("invalid SVG: "), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_code_gets_its_import_meta_url_and_plain_js_keeps_its_imports() {
        let dir = std::env::temp_dir().join(format!("nsh-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in [
            (
                "App.tsx",
                "import { mount, Text } from \"nsh\";\nimport data from \"./data.json\";\nimport { here } from \"./lib.js\";\nmount(() => <Text>{data.note + here}</Text>);\n",
            ),
            ("data.json", "{ \"note\": \"uses import.meta.url\" }"),
            (
                "lib.js",
                "import { unused } from \"./polyfill.js\";\nexport const here = import.meta.url;\n",
            ),
            (
                "polyfill.js",
                "globalThis.polyfilled = true;\nexport const unused = 1;\n",
            ),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let bundle = bundle_app(&dir, false);
        let code = &bundle.code;
        assert!(code.contains("uses import.meta.url"), "{code}");
        assert!(
            code.contains("metaUrl as ") && code.contains("(`lib.js`)"),
            "{code}"
        );
        assert!(code.contains("polyfilled"), "{code}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn development_bundles_await_at_the_top_level() {
        let dir = single(
            "hot-await",
            "import { mount, Text } from \"nsh\";\n\
             import { value } from \"./store\";\n\
             import { plain } from \"./plain\";\n\
             const later = async () => await value;\n\
             mount(() => <Text>{value}{plain}{later}</Text>);\n",
        );
        std::fs::write(
            dir.join("store.ts"),
            "export const value = (await Promise.resolve({ v: await 'first' })).v;\n",
        )
        .unwrap();
        std::fs::write(dir.join("plain.ts"), "export const plain = 1;\n").unwrap();
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let (code, _) = hot.script();
        let store = hot.modules.iter().find(|m| m.id == "store.js").unwrap();
        assert!(store.awaits && store.waits == Some(vec![]), "{code}");
        // Each `await` back in its place, binding as it did.
        assert!(!code.contains(crate::hot::AWAIT), "{code}");
        let at = |s: &str| store.code.find(s).unwrap_or_else(|| panic!("{s}: {code}"));
        assert!(at("((await    (Promise.resolve({") < at("((await    (\"first\")"));
        assert!(at("\"first\")))            ") < at("}))))            .v"));
        // The entry waits for what it imports, in order; it does not await itself.
        let app = hot.modules.iter().find(|m| m.id == "App.js").unwrap();
        assert!(!app.awaits, "{code}");
        let waits = app.waits.as_deref().unwrap();
        assert!(
            waits.ends_with(&["store.js".to_owned(), "plain.js".to_owned()]),
            "{waits:?}"
        );
        assert!(
            code.contains("async () => await require_store.value"),
            "{code}"
        );
        assert!(
            hot.modules
                .iter()
                .find(|m| m.id == "plain.js")
                .unwrap()
                .waits
                .is_none()
        );
        assert!(
            code.contains(
                "__nsh_hot.define(\"store.js\", async function (module, exports, require) {"
            ),
            "{code}"
        );
        assert!(code.contains("\"store.js\", \"plain.js\"]);"), "{code}");
        assert!(code.contains("await __nsh_hot.start(\"App.js\""), "{code}");
        // An edit keeping what a module waits for updates in place, its factory still async.
        std::fs::write(
            dir.join("store.ts"),
            "export const value = await 'second';\n",
        )
        .unwrap();
        let edited = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let HotPatch::Update { code, .. } = edited.patch(&hot) else {
            panic!("expected an update");
        };
        assert!(
            code.contains("\"store.js\": async function (module, exports, require) {"),
            "{code}"
        );
        // One that changes it reloads.
        std::fs::write(dir.join("plain.ts"), "export const plain = await 1;\n").unwrap();
        let awaiting = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(matches!(awaiting.patch(&edited), HotPatch::Reload));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn development_bundles_await_a_long_argument_spread_over_lines() {
        let dir = single(
            "hot-await-long",
            "import { mount, Text } from \"nsh\";\n\
             import { value } from \"./store\";\n\
             mount(() => <Text>{value}</Text>);\n",
        );
        let fields: String = (0..40)
            .map(|i| format!("  field_number_{i}: `a fairly long template value {i}`,\n"))
            .collect();
        std::fs::write(
            dir.join("store.ts"),
            format!(
                "const load = (o: object, ...rest: unknown[]) => Promise.resolve([o, rest]);\n\
                 export const value = await load(\n{{\n{fields}}},\n  \"second argument\",\n  [1, 2, 3],\n);\n"
            ),
        )
        .unwrap();
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let store = hot.modules.iter().find(|m| m.id == "store.js").unwrap();
        assert!(store.awaits, "{}", store.code);
        assert!(!store.code.contains(crate::hot::AWAIT), "{}", store.code);
        assert!(store.code.contains("((await    (load("), "{}", store.code);
        assert!(store.code.contains("field_number_39"), "{}", store.code);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn development_bundles_require_what_they_import_dynamically() {
        let dir = app("hot");
        let (code, _) = bundle_hot(&dir.join("App.tsx"), &[]).unwrap().script();
        assert!(code.contains("require(\"./Screen.js\")"), "{code}");
        assert!(!code.contains("import("), "{code}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shared_sources_are_watched() {
        let dir = app("shared-watch");
        let entry_dir = dir.join("example");
        let ui = dir.join("ui");
        std::fs::create_dir_all(&entry_dir).unwrap();
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::write(ui.join("index.ts"), "export const label = 'shared';").unwrap();
        std::fs::write(entry_dir.join("nsh.json"), r#"{}"#).unwrap();
        std::fs::write(
            entry_dir.join("App.tsx"),
            "import { mount, Text } from 'nsh'; import { label } from '../ui'; mount(() => <Text>{label}</Text>);",
        )
        .unwrap();
        let built = bundle_app(&entry_dir, false);
        let hot = bundle_hot(&entry_dir.join("App.tsx"), &[]).unwrap();
        for files in [&built.watch_files, &hot.watch_files] {
            assert!(files.contains(&dunce::canonicalize(ui.join("index.ts")).unwrap()));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn imported_assets_config_and_locales_are_watched() {
        let dir = app("assets-watch");
        let mut png_1x = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png_1x.extend(4u32.to_be_bytes());
        png_1x.extend(4u32.to_be_bytes());
        png_1x.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let mut png_2x = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png_2x.extend(8u32.to_be_bytes());
        png_2x.extend(8u32.to_be_bytes());
        png_2x.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        std::fs::create_dir_all(dir.join("img")).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(dir.join("locales")).unwrap();
        std::fs::write(dir.join("img/logo.png"), &png_1x).unwrap();
        std::fs::write(dir.join("img/logo@2x.png"), &png_2x).unwrap();
        std::fs::write(dir.join("data/payload.bin"), b"\0\x01").unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{}"#).unwrap();
        std::fs::write(dir.join("locales/en.json"), r#"{"hello":"Hello"}"#).unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { Image, mount } from 'nsh';\n\
             import logo from './img/logo.png';\n\
             import payload from './data/payload.bin?url';\n\
             console.log(payload);\n\
             mount(() => <Image src={logo} />);\n",
        )
        .unwrap();
        let built = bundle_app(&dir, false);
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        for files in [&built.watch_files, &hot.watch_files] {
            for expected in [
                "img/logo.png",
                "img/logo@2x.png",
                "data/payload.bin",
                "nsh.json",
                "locales/en.json",
            ] {
                let canonical = dunce::canonicalize(dir.join(expected)).unwrap();
                assert!(
                    files.contains(&canonical),
                    "missing {expected} from watch_files: {files:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bundles_ignore_the_apps_tsconfig() {
        // As an app is before any nsh command wrote `.nsh/tsconfig.json`, with
        // `paths` only the type checker may follow.
        let dir = app("tsconfig");
        std::fs::write(
            dir.join("tsconfig.json"),
            r#"{ "extends": "./.nsh/tsconfig.json",
                 "compilerOptions": { "paths": { "./shared": ["./missing.d.ts"] } } }"#,
        )
        .unwrap();
        let code = bundle_app(&dir, false).code;
        assert!(code.contains("second screen"), "{code}");
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(
            hot.modules.iter().any(|m| m.id.contains("shared")),
            "{:?}",
            hot.modules
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An app importing a package whose browser build uses the DOM, a module
    /// an alias replaces and one it leaves out; `resolve` is its nsh.json's.
    fn resolving_app(name: &str, resolve: Option<&str>) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nsh-resolve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pkg = dir.join("node_modules/entities");
        std::fs::create_dir_all(&pkg).unwrap();
        let files = [
            (
                "App.tsx",
                "import { decode } from \"entities\";\n\
                 import { name } from \"dom-only\";\n\
                 import \"polyfill\";\n\
                 console.log(decode(\"amp\"), name, process.env.NODE_ENV);\n",
            ),
            ("shim.ts", "export const name = \"shimmed\";\n"),
            (
                "node_modules/entities/package.json",
                r#"{ "name": "entities", "browser": "./dom.js",
                     "exports": { ".": { "browser": "./dom.js", "default": "./plain.js" } } }"#,
            ),
            (
                "node_modules/entities/dom.js",
                "export const decode = (s) => document.title + s;\n",
            ),
            (
                "node_modules/entities/plain.js",
                "export const decode = (s) => \"plain build \" + s;\n",
            ),
        ];
        for (file, code) in files {
            std::fs::write(dir.join(file), code).unwrap();
        }
        if let Some(resolve) = resolve {
            std::fs::write(
                dir.join("nsh.json"),
                format!("{{ \"resolve\": {resolve} }}"),
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn packages_resolve_their_browser_builds_by_default() {
        let dir = resolving_app(
            "default",
            Some(r#"{ "alias": { "dom-only": "./shim.ts", "polyfill": false } }"#),
        );
        let code = bundle_app(&dir, false).code;
        assert!(code.contains("document.title"), "{code}");
        assert!(code.contains("shimmed"), "{code}");
        assert!(code.contains("production"), "{code}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolve_conditions_replace_the_browser_condition() {
        let dir = resolving_app(
            "conditions",
            Some(
                r#"{ "conditions": ["worker"], "alias": { "dom-only": "./shim.ts", "polyfill": false } }"#,
            ),
        );
        let code = bundle_app(&dir, false).code;
        assert!(code.contains("plain build"), "{code}");
        assert!(!code.contains("document"), "{code}");
        assert!(code.contains("shimmed"), "{code}");
        // `process.env.NODE_ENV` is still defined, as for the browser.
        assert!(code.contains("production"), "{code}");
        assert!(!code.contains("process.env"), "{code}");
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let module = hot
            .modules
            .iter()
            .find(|m| m.id.contains("plain"))
            .map(|m| &m.code);
        assert!(
            module.is_some_and(|c| c.contains("plain build")),
            "{:?}",
            hot.modules
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A TSX nshm installed outside the app (`~/.nsh/nshms`) importing a
    /// package: the walk up from it finds no `node_modules`, so the import
    /// fails the build rather than staying an import the app cannot load;
    /// `"resolve"` `"alias"` to the file of the app's installed package
    /// resolves it, and the package's own imports, from the app.
    #[test]
    fn an_import_nothing_resolves_fails_the_build() {
        let root = std::env::temp_dir().join(format!("nsh-unresolved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("app");
        let nshm = root.join("nshms/acme-ui/1.0.0");
        for dir in [
            app.join("node_modules/dates/dist"),
            app.join("node_modules/helper"),
            nshm.clone(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let files = [
            (
                app.join("App.tsx"),
                "import { label } from \"acme-ui\";\nconsole.log(label());\n",
            ),
            (
                app.join("node_modules/dates/package.json"),
                r#"{ "name": "dates", "exports": { ".": "./dist/index.js" } }"#,
            ),
            (
                app.join("node_modules/dates/dist/index.js"),
                "import { h } from \"helper\";\nexport const fmt = () => \"dates build \" + h;\n",
            ),
            (
                app.join("node_modules/helper/package.json"),
                r#"{ "name": "helper", "main": "./index.js" }"#,
            ),
            (
                app.join("node_modules/helper/index.js"),
                "export const h = \"helper build\";\n",
            ),
            (
                nshm.join("index.ts"),
                "import { fmt } from \"dates\";\nexport const label = () => fmt();\n",
            ),
        ];
        for (file, code) in files {
            std::fs::write(file, code).unwrap();
        }
        let ui = nshm.join("index.ts");
        let config = |aliases: &str| {
            std::fs::write(
                app.join("nsh.json"),
                format!(r#"{{ "resolve": {{ "alias": {{ "acme-ui": {ui:?}{aliases} }} }} }}"#),
            )
            .unwrap();
        };
        let build = || {
            bundle(&BundleOptions {
                entry: app.join("App.tsx"),
                ..Default::default()
            })
        };
        config("");
        let error = build().unwrap_err().plain;
        assert!(
            error.contains("dates") && error.contains("\"resolve\" \"alias\""),
            "{error}"
        );
        assert!(!error.contains("external dependency"), "{error}");
        let hot = bundle_hot(&app.join("App.tsx"), &[]).unwrap_err().plain;
        assert!(hot.contains("dates"), "{hot}");
        config(r#", "dates": "./node_modules/dates/dist/index.js""#);
        let code = build().unwrap().code;
        assert!(
            code.contains("dates build") && code.contains("helper build"),
            "{code}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Node's builtins are no modules of nsh; an alias gives one a stand-in.
    #[test]
    fn a_node_builtin_takes_its_stand_in_from_an_alias() {
        let dir = single(
            "alias-builtin",
            "import { readFileSync } from \"node:fs\";\n\
             import { mount, Text } from \"nsh\";\n\
             mount(() => <Text>{String(readFileSync)}</Text>);\n",
        );
        std::fs::write(dir.join("fs-shim.ts"), "export const readFileSync = 1;\n").unwrap();
        let build = |alias: bool| {
            let nsh_json = if alias {
                r#"{ "resolve": { "alias": { "node:fs": "./fs-shim.ts" } } }"#
            } else {
                "{}"
            };
            std::fs::write(dir.join("nsh.json"), nsh_json).unwrap();
            bundle(&BundleOptions {
                entry: dir.join("App.tsx"),
                ..Default::default()
            })
        };
        let error = build(false).unwrap_err().plain;
        assert!(error.contains("nsh has no module `node:fs`"), "{error}");
        build(true).unwrap();
    }

    /// An nshm's Rust module, which `nsh.lock` names: imported natively
    /// where the build's hosts serve it, refused where its target leaves
    /// it out (`nsh.json` `"dependencies"` `"targets"`), unless an alias
    /// stands in for it there; an `import()` of it stays.
    #[test]
    fn a_left_out_nshm_module_takes_its_stand_in_or_fails_the_build() {
        let dir = single(
            "left-out-nshm",
            "import * as speech from \"acme-speech\";\n\
             import { mount, Text } from \"nsh\";\n\
             mount(() => <Text>{String(speech.Speech)}</Text>);\n",
        );
        std::fs::write(
            dir.join("stand-in.ts"),
            "export const Speech = \"the stand-in\";\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(crate::nshm::LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "acme-speech-rs", "source": "crates.io", "version": "1.0.0", "module": "acme-speech" }
            ] }"#,
        )
        .unwrap();
        let with = |linked: bool| {
            bundle(&BundleOptions {
                entry: dir.join("App.tsx"),
                ui_sets: if linked {
                    vec![nsh_core::element::Registry::ui_set("acme-speech").into()]
                } else {
                    Vec::new()
                },
                ..Default::default()
            })
        };
        let native = with(true).unwrap();
        assert!(native.natives.iter().any(|n| n == "acme-speech"));
        let error = with(false).unwrap_err().plain;
        assert!(
            error.contains("`acme-speech` is not linked for this target")
                && error.contains("acme-speech-rs"),
            "{error}"
        );
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "resolve": { "alias": { "acme-speech": "./stand-in.ts" } } }"#,
        )
        .unwrap();
        // The module wins over the alias where it is linked.
        let native = with(true).unwrap();
        assert!(native.natives.iter().any(|n| n == "acme-speech"));
        assert!(!native.code.contains("the stand-in"), "{}", native.code);
        let stand_in = with(false).unwrap();
        assert!(stand_in.natives.iter().all(|n| n != "acme-speech"));
        assert!(stand_in.code.contains("the stand-in"), "{}", stand_in.code);
        // Without the alias, an `import()` builds: it runs where linked.
        std::fs::remove_file(dir.join("nsh.json")).unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, Text, platform } from \"nsh\";\n\
             if (platform.os !== \"web\") import(\"acme-speech\").then((m) => console.log(m));\n\
             mount(() => <Text>hi</Text>);\n",
        )
        .unwrap();
        let dynamic = with(false).unwrap();
        assert!(
            dynamic.code.contains("import(\"acme-speech\")"),
            "{}",
            dynamic.code
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolve_options_it_cannot_read_are_left_out() {
        let dir = resolving_app(
            "lenient",
            Some(r#"{ "conditions": "worker", "alias": { "a": 1, "b": false }, "x": 1 }"#),
        );
        let setup = ResolveSetup::read(&dir).unwrap();
        assert_eq!(setup.conditions, None);
        assert_eq!(setup.alias, [("b".to_owned(), vec![None])]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An entry in a directory of its app (`tests/MenuApp.tsx`, which a
    /// test opens) is built with the app's `nsh.json`: its theme's tokens
    /// are classes, not unknown ones, and the renderer gets its theme.
    #[test]
    fn an_entry_below_its_app_is_built_with_the_apps_nsh_json() {
        let dir = std::env::temp_dir().join(format!("nsh-app-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(
            dir.join("nsh.json"),
            r##"{ "tailwind": { "colors": { "overlay-strong": "#123456" } }, "appearance": "dark" }"##,
        )
        .unwrap();
        let code = "import { mount, View } from \"nsh\";\n\
                    mount(() => <View class=\"bg-overlay-strong\" />);\n";
        std::fs::write(dir.join("App.tsx"), code).unwrap();
        let entry = dir.join("tests/MenuApp.tsx");
        std::fs::write(&entry, code).unwrap();
        // The renderer gets the app's theme ...
        let bundle = bundle(&BundleOptions {
            entry,
            minify: false,
            split: false,
            ui_sets: Vec::new(),
            ..Default::default()
        })
        .unwrap();
        assert!(bundle.code.contains("#123456"), "{}", bundle.code);
        for sub in ["tests", ".nsh/test"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            assert_eq!(app_dir(&dir.join(sub)), dir, "{sub}");
        }
        // ... and the class check knows its tokens: the same setup.
        let setup = tailwind_setup(
            &app_dir(&dir.join("tests")),
            false,
            &AppInfo::default(),
            &[],
        )
        .unwrap();
        assert_eq!(
            crate::classes::check_source(code, oxc::span::SourceType::tsx(), &setup.theme),
            []
        );
        // An app of its own in a directory of another keeps its own.
        let inner = dir.join("examples/inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("App.tsx"), code).unwrap();
        assert_eq!(app_dir(&inner), inner);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The header of a `w`×`h` PNG: all the image size reader looks at.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        out.extend(w.to_be_bytes());
        out.extend(h.to_be_bytes());
        out.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        out
    }

    /// An app (with an `nsh.json` when `config`) with `assets/dot.png`, an
    /// `App.tsx` and `files` (path, code) of its own, such as an entry a
    /// test opens below it (`tests/SubApp.tsx`).
    fn asset_app(name: &str, config: bool, files: &[(&str, &str)]) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nsh-asset-root-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        if config {
            std::fs::write(dir.join("nsh.json"), "{}").unwrap();
        }
        std::fs::write(dir.join("assets/dot.png"), png(4, 4)).unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, View } from \"nsh\";\nmount(() => <View />);\n",
        )
        .unwrap();
        for (file, code) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, code).unwrap();
        }
        dunce::canonicalize(&dir).unwrap()
    }

    /// An entry showing the image `import`.
    fn showing(import: &str) -> String {
        format!(
            "import {{ Image, mount }} from \"nsh\";\nimport dot from \"{import}\";\nmount(() => <Image src={{dot}} />);\n"
        )
    }

    fn release(entry: &std::path::Path) -> Result<Bundle, BundleError> {
        bundle(&BundleOptions {
            entry: entry.to_path_buf(),
            minify: false,
            split: false,
            ui_sets: Vec::new(),
            ..Default::default()
        })
    }

    /// A hot bundle's whole script.
    fn hot_code(bundle: &HotBundle) -> String {
        bundle.script().0
    }

    /// An entry below its app (`tests/SubApp.tsx`, which a test opens)
    /// names the files it imports from the app's directory, as the app's
    /// own entry does, and ships them, in both kinds of bundle (#1483).
    #[test]
    fn an_entry_below_the_app_names_assets_from_the_app() {
        let sub = showing("../assets/dot.png");
        let dir = asset_app("below", true, &[("tests/SubApp.tsx", &sub)]);
        let entry = dir.join("tests/SubApp.tsx");
        let built = release(&entry).unwrap();
        assert!(
            built.code.contains("\"asset:/assets/dot.png\""),
            "{}",
            built.code
        );
        assert_eq!(built.assets, [PathBuf::from("assets/dot.png")]);
        assert_eq!(built.asset_root, dir);
        let hot = bundle_hot(&entry, &[]).unwrap();
        let code = hot_code(&hot);
        assert!(code.contains("\"asset:/assets/dot.png\""), "{code}");
        assert_eq!(hot.assets, [PathBuf::from("assets/dot.png")]);
        assert_eq!(hot.asset_root, dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An entry kept outside its app (a tool's, `nsh run --app <dir>`) is
    /// built as the app: the app's `nsh.json` and the names its files have
    /// from the app's directory, in both kinds of bundle. In a hot bundle the
    /// app's modules keep the names its own entry gives them, so an update
    /// finds them; the entry's own are named from there too.
    #[test]
    fn an_entry_outside_its_app_is_built_as_the_app() {
        let shown = "import { Image, View } from \"nsh\";\nimport dot from \"../assets/dot.png\";\n\
                     export function Shown() { return <View><Image src={dot} /></View>; }\n";
        let dir = asset_app("outside-entry", true, &[("src/Shown.tsx", shown)]);
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "capabilities": { "host": ["tool"] } }"#,
        )
        .unwrap();
        let tool = dir.with_file_name(format!(
            "{}-tool",
            dir.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&tool);
        std::fs::create_dir_all(&tool).unwrap();
        let shown = dir
            .join("src/Shown.tsx")
            .to_string_lossy()
            .replace('\\', "/");
        std::fs::write(tool.join("Helper.ts"), "export const label = \"tool\";\n").unwrap();
        std::fs::write(
            tool.join("Stage.tsx"),
            format!(
                "import {{ mount }} from \"nsh\";\nimport {{ Shown }} from {shown:?};\n\
                 import {{ label }} from \"./Helper\";\nmount(() => <Shown key={{label}} />);\n"
            ),
        )
        .unwrap();
        let entry = tool.join("Stage.tsx");
        let built = bundle(&BundleOptions {
            entry: entry.clone(),
            app_dir: Some(dir.clone()),
            ..Default::default()
        })
        .unwrap();
        assert!(
            built.code.contains("\"asset:/assets/dot.png\""),
            "{}",
            built.code
        );
        assert_eq!(built.assets, [PathBuf::from("assets/dot.png")]);
        assert_eq!(built.asset_root, dir);
        assert!(built.capabilities.is_some(), "the app's nsh.json");
        let hot = bundle_hot_in(&entry, Some(&dir), &[]).unwrap();
        assert!(hot_code(&hot).contains("\"asset:/assets/dot.png\""));
        assert_eq!(hot.asset_root, dir);
        assert!(hot.capabilities.is_some(), "the app's nsh.json");
        let ids: Vec<&str> = hot.modules.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"src/Shown.js"), "{ids:?}");
        // The entry finds them from where its own name puts it.
        let stage = hot
            .modules
            .iter()
            .find(|m| m.id.ends_with("-tool/Stage.js"))
            .unwrap();
        assert!(
            stage.code.contains("require(\"../src/Shown.js\")"),
            "{}",
            stage.code
        );
        // The app's own entry names the module alike: an update finds it.
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount } from \"nsh\";\nimport { Shown } from \"./src/Shown\";\nmount(Shown);\n",
        )
        .unwrap();
        let own = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(own.modules.iter().any(|m| m.id == "src/Shown.js"));
        // Without the app's directory, the entry's is the app's: the file
        // is outside it.
        let error = release(&entry).unwrap_err().plain;
        assert!(error.contains("is outside the app's directory"), "{error}");
        let _ = std::fs::remove_dir_all(tool);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_chunk_names_keep_app_paths_and_sanitize_outside_and_drive_paths() {
        assert_eq!(sanitize_hot_chunk_name("src/Shown"), "src/Shown");
        assert_eq!(
            sanitize_hot_chunk_name("src/screens/TripPlanner.meta"),
            "src/screens/TripPlanner.meta"
        );
        assert_eq!(
            sanitize_hot_chunk_name("../../../my-lib/crates/my_components/src/auto_layout.meta"),
            "_up_/_up_/_up_/my-lib/crates/my_components/src/auto_layout.meta"
        );
        assert_eq!(
            sanitize_hot_chunk_name("C:/Users/dev/AppData/Local/My Studio/stages/app/Stage"),
            "C_/Users/dev/AppData/Local/My Studio/stages/app/Stage"
        );
        assert_eq!(sanitize_hot_chunk_name("/abs/mod"), "_abs_/abs/mod");
        assert_eq!(sanitize_hot_chunk_name("./local/mod"), "local/mod");
        assert_eq!(sanitize_hot_chunk_name("..hidden"), "_..hidden");
        assert_eq!(sanitize_hot_chunk_name("a?b:c"), "a_b_c");
    }

    /// An external entry importing both an app module and a module outside the
    /// app bundles hot even when the entry sits on a different root (such as
    /// `%LOCALAPPDATA%` on `C:` with the app and sibling library on `D:` on
    /// Windows).
    #[test]
    fn an_entry_on_another_root_bundles_hot_with_outside_modules() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-cross-root-hot")
            .join(format!("p-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let app = base.join("apps/sample");
        let lib = base.join("libs/ui");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(app.join("nsh.json"), r#"{}"#).unwrap();
        std::fs::write(app.join("src/Card.ts"), "export const card = 'card';\n").unwrap();
        std::fs::write(
            lib.join("auto_layout.meta.ts"),
            "export const meta = 'auto';\n",
        )
        .unwrap();

        let tool =
            std::env::temp_dir().join(format!("nsh-cross-root-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tool);
        std::fs::create_dir_all(&tool).unwrap();
        let card = app.join("src/Card.ts").to_string_lossy().replace('\\', "/");
        let meta = lib
            .join("auto_layout.meta.ts")
            .to_string_lossy()
            .replace('\\', "/");
        std::fs::write(
            tool.join("Stage.ts"),
            format!(
                "import {{ card }} from {card:?};\nexport const load = () => import({meta:?});\nconsole.log(card);\n"
            ),
        )
        .unwrap();

        let hot = bundle_hot_with_options(&HotOptions {
            entry: tool.join("Stage.ts"),
            app_dir: Some(app.clone()),
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap();
        let ids: Vec<&str> = hot.modules.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"src/Card.js"), "{ids:?}");
        assert!(
            ids.iter().any(|id| id.ends_with("auto_layout.meta.js")),
            "{ids:?}"
        );
        assert!(
            ids.iter()
                .all(|id| !id.starts_with("../") && !id.starts_with('/')),
            "every hot module id is a safe relative path: {ids:?}"
        );

        let _ = std::fs::remove_dir_all(&tool);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The app's own entry names its assets as it always did: its directory
    /// is the app's.
    #[test]
    fn an_app_entry_keeps_its_asset_names() {
        let dir = asset_app("app", true, &[]);
        std::fs::write(dir.join("App.tsx"), showing("./assets/dot.png")).unwrap();
        let built = release(&dir.join("App.tsx")).unwrap();
        assert!(
            built.code.contains("\"asset:/assets/dot.png\""),
            "{}",
            built.code
        );
        assert_eq!(built.assets, [PathBuf::from("assets/dot.png")]);
        assert_eq!(built.asset_root, dir);
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(hot_code(&hot).contains("\"asset:/assets/dot.png\""));
        assert_eq!(hot.asset_root, dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file beside an entry below its app is named by its path in the
    /// app, as a package of the app holds it.
    #[test]
    fn an_asset_beside_a_sub_entry_is_named_from_the_app() {
        let sub = showing("./x.png");
        let dir = asset_app("beside", true, &[("tests/SubApp.tsx", &sub)]);
        std::fs::write(dir.join("tests/x.png"), png(2, 2)).unwrap();
        std::fs::write(dir.join("tests/x@2x.png"), png(4, 4)).unwrap();
        let built = release(&dir.join("tests/SubApp.tsx")).unwrap();
        assert!(
            built.code.contains("\"asset:/tests/x.png\""),
            "{}",
            built.code
        );
        // Its pixel-density variant too.
        assert_eq!(
            built.assets,
            [
                PathBuf::from("tests/x.png"),
                PathBuf::from("tests/x@2x.png")
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file outside the app's directory fails the build, naming it: a
    /// package holds only the app's directory, so it could not ship.
    #[test]
    fn an_asset_outside_the_app_is_refused() {
        let dir = asset_app("outside", true, &[]);
        let outside = dir.with_file_name(format!(
            "{}.png",
            dir.file_name().unwrap().to_string_lossy()
        ));
        std::fs::write(&outside, png(1, 1)).unwrap();
        let name = outside.file_name().unwrap().to_string_lossy().into_owned();
        for import in [format!("../{name}"), format!("../{name}?url")] {
            std::fs::write(dir.join("App.tsx"), showing(&import)).unwrap();
            let entry = dir.join("App.tsx");
            for error in [
                release(&entry).unwrap_err().plain,
                bundle_hot(&entry, &[]).unwrap_err().plain,
            ] {
                assert!(error.contains(&format!("`../{name}`")), "{error}");
                assert!(error.contains("is outside the app's directory"), "{error}");
                assert!(error.contains(&dir.display().to_string()), "{error}");
            }
        }
        let _ = std::fs::remove_file(outside);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Without an `nsh.json`, the app's directory is the nearest one up
    /// with an `App.tsx`: an entry a test opens and the one `nsh test`
    /// makes for a test file name their assets from it.
    #[test]
    fn an_app_without_nsh_json_roots_at_its_app_tsx() {
        let sub = showing("../assets/dot.png");
        let dir = asset_app("no-config", false, &[("tests/SubApp.tsx", &sub)]);
        for below in ["tests", ".nsh/test"] {
            std::fs::create_dir_all(dir.join(below)).unwrap();
            assert_eq!(app_dir(&dir.join(below)), dir, "{below}");
        }
        let entry = dir.join("tests/SubApp.tsx");
        let built = release(&entry).unwrap();
        assert!(
            built.code.contains("\"asset:/assets/dot.png\""),
            "{}",
            built.code
        );
        assert_eq!(built.asset_root, dir);
        assert_eq!(bundle_hot(&entry, &[]).unwrap().asset_root, dir);
        // A test file's entry, as `nsh test` writes it.
        std::fs::write(
            dir.join(".nsh/test/a.test.tsx.run.js"),
            "import \"../../tests/SubApp.tsx\";\n",
        )
        .unwrap();
        let built = release(&dir.join(".nsh/test/a.test.tsx.run.js")).unwrap();
        assert!(
            built.code.contains("\"asset:/assets/dot.png\""),
            "{}",
            built.code
        );
        assert_eq!(built.asset_root, dir);
        // With neither above it, an entry's own directory is its root, and
        // nothing above it ships.
        let alone = dir.join("alone");
        std::fs::create_dir_all(&alone).unwrap();
        std::fs::write(alone.join("Main.tsx"), showing("../assets/dot.png")).unwrap();
        std::fs::remove_file(dir.join("App.tsx")).unwrap();
        assert_eq!(app_dir(&alone), alone);
        let error = release(&alone.join("Main.tsx")).unwrap_err().plain;
        assert!(error.contains("is outside the app's directory"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The entry `nsh test` makes for a test file may be written outside
    /// the app (`nsh_testing::TestRun::work_dir`): with the test file as
    /// `asset_root_from`, what the test file imports is named from its app,
    /// with or without an `nsh.json`; without it, from the entry's.
    #[test]
    fn a_test_entry_outside_the_app_names_assets_from_the_test_file() {
        for config in [true, false] {
            let test = showing("../assets/dot.png");
            let dir = asset_app(
                &format!("from-{config}"),
                config,
                &[("tests/a.test.tsx", &test)],
            );
            let work = dir.with_file_name(format!(
                "{}-work",
                dir.file_name().unwrap().to_string_lossy()
            ));
            std::fs::create_dir_all(&work).unwrap();
            let file = dir.join("tests/a.test.tsx");
            let entry = work.join("a.test.tsx.run.js");
            let dir_name = dir.file_name().unwrap().to_string_lossy();
            std::fs::write(
                &entry,
                format!("import '../{dir_name}/tests/a.test.tsx';\n"),
            )
            .unwrap();
            let built = bundle(&BundleOptions {
                entry: entry.clone(),
                asset_root_from: Some(file.clone()),
                ..Default::default()
            })
            .unwrap();
            assert!(
                built.code.contains("\"asset:/assets/dot.png\""),
                "{}",
                built.code
            );
            assert_eq!(built.assets, [PathBuf::from("assets/dot.png")]);
            assert_eq!(built.asset_root, dir);
            // The entry's own directory roots it otherwise, and the file is
            // outside.
            let error = release(&entry).unwrap_err().plain;
            assert!(error.contains("is outside the app's directory"), "{error}");
            let _ = std::fs::remove_dir_all(work);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A font an entry below its app imports is named from the app too
    /// (fonts load by their `asset:/` URL, not through `?url`).
    #[test]
    fn a_font_below_the_app_is_named_from_the_app() {
        let sub = "import { mount, Text } from \"nsh\";\n\
                   import pacifico from \"../assets/Pacifico-Regular.ttf\";\n\
                   mount(() => <Text style={{ fontFamily: pacifico }}>a</Text>);\n";
        let dir = asset_app("font", true, &[("tests/SubApp.tsx", sub)]);
        std::fs::write(
            dir.join("assets/Pacifico-Regular.ttf"),
            include_bytes!("../../../tests/compat/cases/layout/fonts/Pacifico-Regular.ttf"),
        )
        .unwrap();
        let entry = dir.join("tests/SubApp.tsx");
        let built = release(&entry).unwrap();
        assert!(
            built
                .code
                .contains("\"asset:/assets/Pacifico-Regular.ttf\""),
            "{}",
            built.code
        );
        assert_eq!(built.assets, [PathBuf::from("assets/Pacifico-Regular.ttf")]);
        let hot = bundle_hot(&entry, &[]).unwrap();
        assert!(hot_code(&hot).contains("\"asset:/assets/Pacifico-Regular.ttf\""));
        assert_eq!(hot.assets, [PathBuf::from("assets/Pacifico-Regular.ttf")]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The main window's launch options are the `window` beside the entry,
    /// as `app.json`, `nsh run` and `nsh test`'s real-window hosts read it:
    /// an app a test opens below its app's root (`tests/MenuApp.tsx`) does
    /// not start hidden because its app does, headless or in a window.
    #[test]
    fn an_entry_takes_the_window_beside_it() {
        let dir = std::env::temp_dir().join(format!("nsh-window-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "window": { "defaultVisible": false } }"#,
        )
        .unwrap();
        let code = "import { mount, View } from \"nsh\";\nmount(() => <View />);\n";
        std::fs::write(dir.join("App.tsx"), code).unwrap();
        std::fs::write(dir.join("tests/MenuApp.tsx"), code).unwrap();
        let build = |entry: &str| {
            bundle(&BundleOptions {
                entry: dir.join(entry),
                minify: false,
                split: false,
                ui_sets: Vec::new(),
                ..Default::default()
            })
            .unwrap()
        };
        assert_eq!(
            build("App.tsx").main_window.as_deref(),
            Some(r#"{"defaultVisible":false}"#)
        );
        assert_eq!(build("tests/MenuApp.tsx").main_window, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A UTF-8 BOM (a Windows editor's, PowerShell's) in `nsh.json` or the
    /// theme file it names does not make the config unread.
    #[test]
    fn a_utf8_bom_is_taken_off_the_config() {
        let dir = std::env::temp_dir().join(format!("nsh-bom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("nsh.json"),
            format!(
                "\u{feff}{}",
                r##"{
                    "capabilities": { "network": { "hosts": ["api.example.com"] } },
                    "theme": { "tokens": { "primary": { "kind": "color", "value": "#e11d48" } } }
                }"##
            ),
        )
        .unwrap();
        let caps = capabilities(&dir).unwrap().unwrap();
        assert_eq!(caps.network.hosts.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UTF-16 (PowerShell's `>` and Out-File write it on Windows) reads:
    /// with a BOM, and without one, where a NUL in the first two bytes
    /// says UTF-16.
    #[test]
    fn a_utf16_config_reads_too() {
        let dir = std::env::temp_dir().join(format!("nsh-utf16-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let json = r#"{ "capabilities": { "network": { "hosts": ["api.example.com"] } } }"#;
        let encoded = |le: bool, bom: bool| -> Vec<u8> {
            let mut out = Vec::new();
            if bom {
                out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            }
            for unit in json.encode_utf16() {
                let bytes = if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                };
                out.extend_from_slice(&bytes);
            }
            out
        };
        for (le, bom) in [(true, true), (false, true), (true, false)] {
            std::fs::write(dir.join("nsh.json"), encoded(le, bom)).unwrap();
            let caps = capabilities(&dir).unwrap().unwrap();
            assert_eq!(caps.network.hosts.len(), 1, "le {le} bom {bom}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nsh_json_keys_of_a_newer_nsh_are_ignored() {
        let dir = std::env::temp_dir().join(format!("nsh-newer-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("nsh.json"),
            r##"{
                "futureKey": true,
                "appearance": "auto",
                "schemes": ["myapp", { "scheme": "other", "role": "viewer" }],
                "links": [
                    { "host": "Example.com", "paths": ["/orders/*"] },
                    { "host": "new.example", "exclude": ["/admin/*"] },
                    "example"
                ],
                "resolve": { "futureResolveKey": [] },
                "tailwind": {
                    "colors": { "brand": "#7c3aed", "accent": { "light": "#000", "dark": "#fff" } },
                    "futureThemeKey": {}
                },
                "theme": { "tokens": { "primary": { "kind": "color", "value": "#e11d48" } }, "futureThemeMember": 1 },
                "statusBar": { "foreground": "light", "hidden": "on-scroll", "futureStatusBarKey": 1 },
                "capabilities": {
                    "network": { "hosts": ["api.example.com"] },
                    "clipboard": "ask",
                    "statusBar": true,
                    "futureCapability": true
                }
            }"##,
        )
        .unwrap();
        assert!(ResolveSetup::read(&dir).is_ok());
        let setup = tailwind_setup(&dir, false, &AppInfo::default(), &[]).unwrap();
        assert!(setup.theme.color("brand").is_some());
        assert_eq!(setup.appearance, None);
        assert!(setup.status_bar.is_some());
        assert_eq!(url_schemes(&dir).unwrap(), ["myapp"]);
        // A link of a newer NSH's is left out whole.
        let links = app_links(&dir).unwrap();
        assert_eq!(links.schemes(), ["myapp"]);
        assert_eq!(links.web().len(), 1);
        assert_eq!(links.web()[0].host(), "example.com");
        assert_eq!(links.web()[0].paths(), ["/orders/*"]);
        let caps = capabilities(&dir).unwrap().unwrap();
        assert_eq!(caps.network.hosts.len(), 1);
        assert!(caps.status_bar);
        // A value of a form this NSH does not know grants nothing.
        assert!(!caps.clipboard);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An app whose entry is `code`.
    fn single(name: &str, code: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nsh-import-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("App.tsx"), code).unwrap();
        dir
    }

    fn bundling(dir: &std::path::Path) -> Result<Bundle, BundleError> {
        bundle(&BundleOptions {
            entry: dir.join("App.tsx"),
            minify: false,
            split: false,
            ui_sets: Vec::new(),
            ..Default::default()
        })
    }

    /// What an app's code uses of the native modules, from every chunk of
    /// a split bundle, by the names they export (types left out).
    #[test]
    fn native_use_names_what_every_chunk_imports() {
        let dir = single(
            "use",
            "import { mount, signal, type Signal } from \"nsh\";\n\
             const count: Signal<number> = signal(0);\n\
             const screen = () => import(\"./Screen\");\n\
             mount(() => { count.set(1); return screen; });\n",
        );
        std::fs::write(
            dir.join("Screen.tsx"),
            "import { computed } from \"nsh\";\nexport default computed(() => 1);\n",
        )
        .unwrap();
        let bundle = bundle(&BundleOptions {
            entry: dir.join("App.tsx"),
            minify: true,
            split: true,
            ui_sets: Vec::new(),
            ..Default::default()
        })
        .unwrap();
        assert!(!bundle.chunks.is_empty());
        let names = ["computed", "mount", "signal"].map(String::from);
        assert_eq!(
            bundle.native_use.imports.get("nsh"),
            Some(&crate::Imported::Names(names.into_iter().collect()))
        );
        assert!(!bundle.native_use.global_crypto && !bundle.native_use.computed_import);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An app that reads an export off a namespace, so that shells without
    /// it still run it, uses that export only: once bundled and minified.
    #[test]
    fn native_use_names_what_a_namespace_is_read_for() {
        let dir = single(
            "namespace",
            "import * as base from \"nsh/base\";\n\
             import { mount, Text } from \"nsh\";\n\
             const EmojiPicker = (base as any).EmojiPicker;\n\
             mount(() => (EmojiPicker ? <EmojiPicker /> : <Text>none</Text>));\n",
        );
        let bundle = bundle(&BundleOptions {
            entry: dir.join("App.tsx"),
            minify: true,
            split: false,
            ui_sets: vec![nsh_base::registry().into()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            bundle.native_use.imports.get("nsh/base"),
            Some(&crate::Imported::Names(
                ["EmojiPicker".to_owned()].into_iter().collect()
            )),
            "{}",
            bundle.code
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn named_imports_the_module_does_not_export_fail_the_build() {
        let dir = single(
            "missing",
            "import { mount, Text } from \"nsh\";\n\
             import { AnimatedValu } from \"nsh\";\n\
             mount(() => <Text>{String(AnimatedValu)}</Text>);\n",
        );
        let error = bundling(&dir).unwrap_err().plain;
        assert!(error.contains("App.tsx"), "{error}");
        assert!(
            error.contains("`nsh` has no export `AnimatedValu`"),
            "{error}"
        );
        assert!(error.contains("2:"), "{error}");
        assert!(error.contains("did you mean `AnimatedValue`?"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn named_imports_with_swapped_letters_suggest_the_export() {
        let dir = single(
            "missing-swapped",
            "import { mount, Txet } from \"nsh\";\n\
             mount(() => <Txet>hi</Txet>);\n",
        );
        let error = bundling(&dir).unwrap_err().plain;
        assert!(error.contains("`nsh` has no export `Txet`"), "{error}");
        assert!(error.contains("did you mean `Text`?"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn named_imports_of_what_a_module_exports_and_types_bundle() {
        let dir = single(
            "present",
            "import { mount, Text, type NoSuchType, NoSuchProps } from \"nsh\";\n\
             let props: NoSuchProps | NoSuchType | undefined;\n\
             import { AnimatedValue as V } from \"nsh\";\n\
             import type { Gone } from \"nsh\";\n\
             import * as animated from \"nsh\";\n\
             mount(() => <Text>{String(V)}{String(animated)}</Text>);\n",
        );
        bundling(&dir).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An `App.tsx` bundled with a module `re.ts` of `code` it imports, next
    /// to a module `local.ts` that exports `Local`.
    fn reexporting(name: &str, code: &str) -> (PathBuf, Result<Bundle, BundleError>) {
        let dir = single(
            name,
            "import { mount } from \"nsh\";\n\
             import * as re from \"./re\";\n\
             mount(() => String(re));\n",
        );
        std::fs::write(dir.join("re.ts"), code).unwrap();
        std::fs::write(dir.join("local.ts"), "export const Local = 1;\n").unwrap();
        let bundle = bundling(&dir);
        (dir, bundle)
    }

    #[test]
    fn reexports_the_module_does_not_export_fail_the_build() {
        let (dir, bundle) = reexporting(
            "reexport-missing",
            "export { Text } from \"nsh\";\nexport { Txt as T } from \"nsh\";\n",
        );
        let error = bundle.unwrap_err().plain;
        assert!(error.contains("re.ts"), "{error}");
        assert!(error.contains("`nsh` has no export `Txt`"), "{error}");
        assert!(error.contains("2:"), "{error}");
        assert!(error.contains("did you mean `Text`?"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
        // A type re-exported without `type` stays, and is no export.
        let (dir, bundle) = reexporting("reexport-type", "export { NoSuchProps } from \"nsh\";\n");
        let error = bundle.unwrap_err().plain;
        assert!(
            error.contains("`nsh` has no export `NoSuchProps`"),
            "{error}"
        );
        assert!(
            error.contains("if `NoSuchProps` is a type, write `export type`"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reexports_of_what_a_module_exports_and_types_bundle() {
        let (dir, bundle) = reexporting(
            "reexport-present",
            "export { Text, AnimatedValue as V } from \"nsh\";\n\
             export type { NoSuchType } from \"nsh\";\n\
             export { type NoSuchProps, signal } from \"nsh\";\n\
             export * from \"nsh\";\n\
             export * as animated from \"nsh\";\n\
             export { Local as Txet } from \"./local\";\n",
        );
        bundle.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A module without JSX, which the bundler compiles itself, is checked
    /// alike: its names used as values, not its types.
    #[test]
    fn named_imports_of_modules_without_jsx_are_checked() {
        let (dir, bundle) = reexporting(
            "import-ts",
            "import { signal, NoSuchProps, type NoSuchType } from \"nsh\";\n\
             import { AnimatedValu } from \"nsh\";\n\
             let props: NoSuchProps | NoSuchType | typeof AnimatedValu | undefined;\n\
             export const count = signal(0);\n",
        );
        bundle.unwrap();
        let _ = std::fs::remove_dir_all(dir);
        let (dir, bundle) = reexporting(
            "import-ts-missing",
            "import { signal } from \"nsh\";\n\
             import { AnimatedValu } from \"nsh\";\n\
             export const count = signal(AnimatedValu);\n",
        );
        let error = bundle.unwrap_err().plain;
        assert!(error.contains("re.ts"), "{error}");
        assert!(
            error.contains("`nsh` has no export `AnimatedValu`"),
            "{error}"
        );
        assert!(error.contains("did you mean `AnimatedValue`?"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn development_bundles_refuse_what_a_ui_set_does_not_export() {
        let dir = single(
            "hot",
            "import { mount } from \"nsh\";\n\
             import { Buton } from \"nsh/base\";\n\
             mount(() => <Buton title=\"Go\" />);\n",
        );
        let ui_sets = [nsh_base::registry().into()];
        let Err(error) = bundle_hot(&dir.join("App.tsx"), &ui_sets) else {
            panic!("bundled");
        };
        let error = error.plain;
        assert!(
            error.contains("`nsh/base` has no export `Buton`"),
            "{error}"
        );
        assert!(error.contains("did you mean `Button`?"), "{error}");
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount } from \"nsh\";\n\
             import { Button } from \"nsh/base\";\n\
             mount(() => <Button title=\"Go\" />);\n",
        )
        .unwrap();
        bundle_hot(&dir.join("App.tsx"), &ui_sets).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An extension keeps its entry's default export (the `activate` its
    /// host calls), sets up nothing of the app, names its files under
    /// `asset:/ext/<id>/`, and is refused without a default export, split,
    /// or importing what is neither native nor bundled.
    #[test]
    fn an_extension_keeps_its_activate_and_sets_up_nothing() {
        let dir = asset_app(
            "extension",
            false,
            &[
                (
                    "nsh.json",
                    r##"{ "id": "com.example.app.report", "tailwind": { "colors": { "brand": "#ff0000" } } }"##,
                ),
                ("locales/en.json", r#"{ "hello": "Hello" }"#),
                (
                    "Extension.tsx",
                    "import { Image, View } from \"nsh\";\nimport dot from \"./assets/dot.png\";\n\
                     export default function activate(host: { add(page: unknown): void }) {\n  \
                     host.add(() => <View><Image src={dot} /></View>);\n}\n",
                ),
                ("NoDefault.tsx", "export function activate() {}\n"),
                (
                    "Imports.tsx",
                    "import { api } from \"host-app\";\nexport default function activate() { api(); }\n",
                ),
            ],
        );
        let build = |entry: &str, split: bool| {
            bundle(&BundleOptions {
                entry: dir.join(entry),
                minify: true,
                split,
                extension: Some("com.example.app.report".into()),
                ..Default::default()
            })
        };
        let built = build("Extension.tsx", false).unwrap();
        assert!(built.code.contains("as default"), "{}", built.code);
        assert!(
            built
                .code
                .contains("asset:/ext/com.example.app.report/assets/dot.png"),
            "{}",
            built.code
        );
        assert_eq!(built.assets, [PathBuf::from("assets/dot.png")]);
        // No `setup`, `target` or translations: those are the host's.
        assert!(!built.code.contains("i18n"), "{}", built.code);
        assert!(!built.code.contains("setup"), "{}", built.code);
        assert!(!built.code.contains("brand"), "{}", built.code);
        nsh_js::compile_bytecode(&built.code, true).unwrap();

        let error = build("NoDefault.tsx", false).unwrap_err().plain;
        assert!(error.contains("default export"), "{error}");
        let error = build("Imports.tsx", false).unwrap_err().plain;
        assert!(
            error.contains("host-app") && error.contains("An extension imports NSH's modules"),
            "{error}"
        );
        assert!(build("Extension.tsx", true).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The class check knows a resolved token set's exact DTCG paths as
/// CSS-variable classes: `bg-(--theme.colors.bg.surface)`, `rounded-(--theme.radius.card)`.
#[cfg(test)]
mod token_variable_classes {
    use nsh_core::element::{ResolvedTokens, Token};
    use oxc::span::SourceType;

    #[test]
    fn resolved_tokens_resolve_as_dtcg_path_variables() {
        let mut tokens = ResolvedTokens::new();
        tokens.insert(
            "theme.colors.bg.surface",
            Token::Color(nsh_core::color::rgb(0x111111).into()),
        );
        tokens.insert("theme.radius.card", Token::Number(6.0));
        let mut theme = nsh_core::tailwind::Theme::default();
        theme.set_tokens(&tokens);
        let unknown: Vec<String> = crate::classes::check_source(
            r#"const a = <View class="bg-(--theme.colors.bg.surface) rounded-(--theme.radius.card) text-(--theme.colors.missing)" />;"#,
            SourceType::tsx(),
            &theme,
        )
        .into_iter()
        .map(|u| u.class)
        .collect();
        assert_eq!(unknown, ["text-(--theme.colors.missing)"]);
    }
}

/// Incremental per-module HMR transform cache and single-module fast path.
#[cfg(test)]
mod hot_cache_tests {
    use super::{BundleOptions, HotCache, HotPatch, bundle};

    #[test]
    fn incremental_hot_cache_retransforms_only_changed_module_and_falls_back_on_graph_and_config_changes()
     {
        let dir = std::env::temp_dir().join(format!("nsh-hot-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "CacheTest" }"#).unwrap();
        let badge = dir.join("src/Badge.tsx");
        let card = dir.join("src/Card.tsx");
        let entry = dir.join("App.tsx");
        std::fs::write(
            &badge,
            "import { Text } from \"nsh\";\n\
             export function Badge(props: { label: string }) {\n\
               return <Text>{props.label}</Text>;\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            &card,
            "import { View, Text } from \"nsh\";\n\
             import { Badge } from \"./Badge\";\n\
             export function Card(props: { title: string }) {\n\
               return <View class=\"p-2\"><Text>{props.title}</Text><Badge label=\"v1\" /></View>;\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            &entry,
            "import { mount, View } from \"nsh\";\n\
             import { Card } from \"./src/Card\";\n\
             export function App() {\n\
               return <View><Card title=\"Hello\" /></View>;\n\
             }\n\
             mount(App);\n",
        )
        .unwrap();

        let mut cache = HotCache::new().unwrap();

        // 1. Initial build transforms all 3 modules.
        let first = cache.bundle(&entry, None, &[], None, &[]).unwrap();
        let stats1 = cache.last_stats();
        assert!(stats1.full_rebuild, "{stats1:?}");
        assert!(!stats1.single_module_fast_path, "{stats1:?}");
        assert_eq!(stats1.retransformed, 3, "{stats1:?}");
        assert_eq!(stats1.cache_hits, 0, "{stats1:?}");

        // 2. Single-file edit in `Card.tsx` (same imports/exports) takes the
        //    single-module fast path and re-transforms ONLY `Card.tsx`.
        std::fs::write(
            &card,
            "import { View, Text } from \"nsh\";\n\
             import { Badge } from \"./Badge\";\n\
             export function Card(props: { title: string }) {\n\
               return <View class=\"p-4\"><Text>{props.title}!</Text><Badge label=\"v2\" /></View>;\n\
             }\n",
        )
        .unwrap();
        let second = cache
            .bundle(&entry, None, &[], None, std::slice::from_ref(&card))
            .unwrap();
        let stats2 = cache.last_stats();
        assert!(stats2.single_module_fast_path, "{stats2:?}");
        assert!(!stats2.full_rebuild, "{stats2:?}");
        assert_eq!(stats2.retransformed, 1, "{stats2:?}");
        assert_eq!(stats2.cache_hits, 2, "{stats2:?}");

        // Patch replaces ONLY `src/Card.js` and runs cleanly in QuickJS!
        let HotPatch::Update {
            code: patch_code, ..
        } = second.patch(&first)
        else {
            panic!("expected incremental HotPatch::Update");
        };
        assert!(patch_code.contains("src/Card.js"), "{patch_code}");
        assert!(!patch_code.contains("src/Badge.js"), "{patch_code}");
        assert!(!patch_code.contains("App.js"), "{patch_code}");
        assert!(patch_code.contains("p-4"), "{patch_code}");

        // Execute initial bundle + fast-path patch in QuickJS to prove runtime validity.
        let host = nsh_js::Host::new().unwrap();
        let (initial_script, _) = first.script();
        host.eval_source(&initial_script).unwrap();
        let mut ops = Vec::new();
        host.take_ops(&mut ops);
        host.eval_source(&patch_code).unwrap();
        ops.clear();
        host.take_ops(&mut ops);
        assert!(
            ops.iter().any(|op| matches!(
                op,
                nsh_core::Op::CreateText { text, .. } | nsh_core::Op::SetText { text, .. } if text == "v2"
            )),
            "fast-path hot patch must update live tree: {ops:?}"
        );

        // 3. Changing `Card.tsx`'s exports triggers full graph relink fallback,
        //    while still serving untouched modules from the transform cache.
        std::fs::write(
            &card,
            "import { View, Text } from \"nsh\";\n\
             import { Badge } from \"./Badge\";\n\
             export const CARD_VERSION = 3;\n\
             export function Card(props: { title: string }) {\n\
               return <View class=\"p-6\"><Text>{props.title}</Text><Badge label=\"v3\" /></View>;\n\
             }\n",
        )
        .unwrap();
        let third = cache
            .bundle(&entry, None, &[], None, std::slice::from_ref(&card))
            .unwrap();
        let stats3 = cache.last_stats();
        assert!(stats3.full_rebuild, "{stats3:?}");
        assert!(!stats3.single_module_fast_path, "{stats3:?}");
        // `Card.tsx` was pre-transformed during fast-path check and cached, so
        // the fallback Rolldown link got cache hits for all 3 modules!
        assert_eq!(stats3.cache_hits, 3, "{stats3:?}");
        assert_eq!(stats3.retransformed, 0, "{stats3:?}");
        assert!(matches!(third.patch(&second), HotPatch::Update { .. }));

        // 4. Editing `nsh.json` invalidates the entire transform cache.
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "CacheTestV2" }"#).unwrap();
        let _fourth = cache
            .bundle(&entry, None, &[], None, &[dir.join("nsh.json")])
            .unwrap();
        let stats4 = cache.last_stats();
        assert!(stats4.full_rebuild, "{stats4:?}");
        assert_eq!(stats4.cache_hits, 0, "{stats4:?}");
        assert_eq!(stats4.retransformed, 3, "{stats4:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_hot_cache_multi_module_benchmark() {
        let dir = std::env::temp_dir().join(format!("nsh_hot_cache_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "BenchApp" }"#).unwrap();

        let count = 24;
        let mut imports = String::from("import { mount, View } from \"nsh\";\n");
        let mut children = String::new();
        for i in 0..count {
            let file = src.join(format!("Panel{i}.tsx"));
            std::fs::write(
                &file,
                format!(
                    "import {{ View, Text }} from \"nsh\";\n\
                     export function Panel{i}(props: {{ label: string }}) {{\n\
                       return <View class=\"p-3 gap-2 bg-zinc-900 rounded-md\">\n\
                         <Text class=\"text-sm font-semibold text-white\">{{props.label}}</Text>\n\
                         <Text class=\"text-xs text-zinc-400\">Panel {i} body</Text>\n\
                       </View>;\n\
                     }}\n"
                ),
            )
            .unwrap();
            imports.push_str(&format!("import {{ Panel{i} }} from \"./src/Panel{i}\";\n"));
            children.push_str(&format!("  <Panel{i} label=\"p{i}\" />\n"));
        }
        let entry = dir.join("App.tsx");
        std::fs::write(
            &entry,
            format!("{imports}function App() {{\n  return <View class=\"p-4 gap-2\">\n{children}</View>;\n}}\nmount(App);\n"),
        )
        .unwrap();

        let mut cache = HotCache::new().unwrap();
        let initial = cache.bundle(&entry, None, &[], None, &[]).unwrap();

        let target = src.join("Panel0.tsx");
        std::fs::write(
            &target,
            "import { View, Text } from \"nsh\";\n\
             export function Panel0(props: { label: string }) {\n\
               return <View class=\"p-4 gap-2 bg-zinc-800 rounded-lg\">\n\
                 <Text class=\"text-sm font-semibold text-white\">{props.label} edited</Text>\n\
                 <Text class=\"text-xs text-zinc-400\">Panel 0 body v2</Text>\n\
               </View>;\n\
             }\n",
        )
        .unwrap();

        // Compare full uncached `bundle_hot` vs incremental `HotCache` fast path.
        let uncached = super::bundle_hot(&entry, &[]).unwrap();
        let incremental = cache
            .bundle(&entry, None, &[], None, std::slice::from_ref(&target))
            .unwrap();
        let stats = cache.last_stats();
        assert!(stats.single_module_fast_path, "{stats:?}");
        assert_eq!(stats.retransformed, 1, "{stats:?}");
        assert_eq!(stats.cache_hits, count, "{stats:?}");
        assert!(matches!(
            incremental.patch(&initial),
            HotPatch::Update { .. }
        ));
        eprintln!(
            "[hot_cache bench ({} modules)] initial={:.1}ms uncached={:.1}ms incremental_fast_path={:.1}ms (speedup={:.2}x)",
            count + 1,
            initial.elapsed_ms,
            uncached.elapsed_ms,
            incremental.elapsed_ms,
            uncached.elapsed_ms / incremental.elapsed_ms.max(0.01),
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_hot_cache_preserves_default_export_for_globbed_meta_and_default_components() {
        let base = std::env::temp_dir().join(format!(
            "nsh-hot-cache-default-export-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("app");
        let stage_dir = base.join("stage");
        std::fs::create_dir_all(dir.join("src/components")).unwrap();
        std::fs::create_dir_all(&stage_dir).unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "MetaDefaultTest" }"#).unwrap();

        let comp = dir.join("src/components/Header.tsx");
        let meta = dir.join("src/components/Header.meta.tsx");
        let default_comp = dir.join("src/components/Banner.tsx");
        let mixed = dir.join("src/components/Mixed.ts");
        let entry = stage_dir.join("Stage.tsx");

        std::fs::write(
            &comp,
            "import { Text } from \"nsh\";\n\
             export function Header(p: { title: string }) {\n\
               return <Text>{p.title}</Text>;\n\
             }\n",
        )
        .unwrap();
        let meta_source = |editable: &str| {
            format!(
                "import {{ Header }} from \"./Header\";\n\
                 export default [\n\
                   {{ id: \"header\", editable: \"{editable}\", component: Header }},\n\
                   {{ id: \"trip-planner\", editable: \"full\", component: Header }},\n\
                 ] as const;\n"
            )
        };
        std::fs::write(&meta, meta_source("full")).unwrap();
        std::fs::write(
            &default_comp,
            "import { Text } from \"nsh\";\n\
             export default function Banner() {\n\
               return <Text>banner-v1</Text>;\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            &mixed,
            "export const TAG = \"tag-v1\";\nexport default { kind: \"mixed-v1\" };\n",
        )
        .unwrap();
        let banner_abs = default_comp.to_string_lossy().replace('\\', "/");
        let mixed_abs = mixed.to_string_lossy().replace('\\', "/");
        std::fs::write(
            &entry,
            format!(
                "import {{ mount, View }} from \"nsh\";\n\
                 import Banner from \"{banner_abs}\";\n\
                 import mixedDefault, {{ TAG }} from \"{mixed_abs}\";\n\
                 const previews = import.meta.glob(\"/**/*.meta.tsx\");\n\
                 (globalThis as any).__checkMeta = () => previews[\"/src/components/Header.meta.tsx\"]();\n\
                 (globalThis as any).__checkMixed = () => mixedDefault.kind + ':' + TAG;\n\
                 export function Stage() {{ return <View><Banner /></View>; }}\n\
                 mount(Stage);\n"
            ),
        )
        .unwrap();

        let mut cache = HotCache::new().unwrap();
        let hot_opts = super::HotOptions {
            entry: entry.clone(),
            app_dir: Some(dir.clone()),
            allow_design_modules: true,
            ..Default::default()
        };
        let first = cache.bundle_with_options(&hot_opts, &[]).unwrap();

        let host = nsh_js::Host::new().unwrap();
        let (initial_script, _) = first.script();
        host.eval_source(&initial_script).unwrap();

        // Before patch: `default` export is the array with `editable: "full"`.
        host.eval_source(
            "globalThis.__before = null; \
             globalThis.__checkMeta().then(m => { globalThis.__before = m && m.default ? m.default[0].editable : 'MISSING'; });",
        )
        .unwrap();
        host.run_jobs();
        host.eval_source(
            "if (globalThis.__before !== 'full') throw new Error('before=' + globalThis.__before);",
        )
        .unwrap();

        // Consecutive meta edits ("full" -> "styles" -> "none" -> "full") all stay on fast path
        // and preserve `module.default` with both entries intact.
        let mut prev = first.clone();
        for mode in ["styles", "none", "full"] {
            std::fs::write(&meta, meta_source(mode)).unwrap();
            let next = cache
                .bundle_with_options(&hot_opts, std::slice::from_ref(&meta))
                .unwrap();
            let stats = cache.last_stats();
            assert!(
                stats.single_module_fast_path,
                "meta edit to {mode} should stay on fast path: {stats:?}"
            );
            let next_meta_code = next
                .modules
                .iter()
                .find(|m| m.id.contains("Header.meta"))
                .unwrap()
                .code
                .clone();
            assert!(
                !next_meta_code.contains("module.exports"),
                "fast-path chunk must never emit module.exports:\n{next_meta_code}"
            );
            assert!(
                next_meta_code.contains("exports.default ="),
                "fast-path chunk must preserve named exports.default:\n{next_meta_code}"
            );
            let HotPatch::Update { code: patch, .. } = next.patch(&prev) else {
                panic!("expected HotPatch::Update for meta edit to {mode}");
            };
            host.eval_source(&patch).unwrap();
            host.eval_source(
                "globalThis.__after = null; \
                 globalThis.__checkMeta().then(m => { globalThis.__after = m && m.default ? m.default[0].editable + ':' + m.default.length + ':' + typeof m.default[0].component : 'MISSING:' + JSON.stringify(Object.keys(m || {})); });",
            )
            .unwrap();
            host.run_jobs();
            let expected = format!("{mode}:2:function");
            host.eval_source(&format!(
                "if (globalThis.__after !== '{expected}') throw new Error('after=' + globalThis.__after);"
            ))
            .unwrap();
            prev = next;
        }

        // Default-export-only component edit stays on fast path and updates live tree.
        std::fs::write(
            &default_comp,
            "import { Text } from \"nsh\";\n\
             export default function Banner() {\n\
               return <Text>banner-v2</Text>;\n\
             }\n",
        )
        .unwrap();
        let after_banner = cache
            .bundle_with_options(&hot_opts, std::slice::from_ref(&default_comp))
            .unwrap();
        assert!(cache.last_stats().single_module_fast_path);
        let HotPatch::Update {
            code: banner_patch, ..
        } = after_banner.patch(&prev)
        else {
            panic!("expected HotPatch::Update for default-export component edit");
        };
        let mut ops = Vec::new();
        host.take_ops(&mut ops);
        host.eval_source(&banner_patch).unwrap();
        ops.clear();
        host.take_ops(&mut ops);
        assert!(
            ops.iter().any(|op| matches!(
                op,
                nsh_core::Op::CreateText { text, .. } | nsh_core::Op::SetText { text, .. } if text == "banner-v2"
            )),
            "fast-path hot patch for default-export component must update live tree: {ops:?}"
        );

        // Mixed default + named export edit stays on fast path and updates both bindings.
        std::fs::write(
            &mixed,
            "export const TAG = \"tag-v2\";\nexport default { kind: \"mixed-v2\" };\n",
        )
        .unwrap();
        let after_mixed = cache
            .bundle_with_options(&hot_opts, std::slice::from_ref(&mixed))
            .unwrap();
        assert!(cache.last_stats().single_module_fast_path);
        let HotPatch::Update {
            code: mixed_patch, ..
        } = after_mixed.patch(&after_banner)
        else {
            panic!("expected HotPatch::Update for mixed export edit");
        };
        host.eval_source(&mixed_patch).unwrap();
        host.eval_source(
            "if (globalThis.__checkMixed() !== 'mixed-v2:tag-v2') throw new Error('mixed=' + globalThis.__checkMixed());",
        )
        .unwrap();

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn incremental_hot_cache_preserves_reexports_const_updates_and_jsx_meta() {
        let base =
            std::env::temp_dir().join(format!("nsh-hot-cache-edge-probes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("app");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "EdgeProbe" }"#).unwrap();

        let other = dir.join("src/Other.ts");
        let reexport_default = dir.join("src/ReexportDefault.ts");
        let reexport_default_as = dir.join("src/ReexportDefaultAs.ts");
        let reexport_all = dir.join("src/ReexportAll.ts");
        let reexport_named = dir.join("src/ReexportNamed.ts");
        let ns_import = dir.join("src/NsImport.ts");
        let def_import = dir.join("src/DefImport.ts");
        let jsx_meta = dir.join("src/JsxMeta.meta.tsx");
        let entry = dir.join("App.tsx");

        std::fs::write(
            &other,
            "export const NAMED = \"named-v1\";\nexport default { kind: \"other-default-v1\" };\n",
        )
        .unwrap();
        std::fs::write(
            &reexport_default,
            "export { default } from \"./Other\";\nexport const VER = \"v1\";\n",
        )
        .unwrap();
        std::fs::write(
            &reexport_default_as,
            "export { default as OtherDef } from \"./Other\";\nexport const VER = \"v1\";\n",
        )
        .unwrap();
        std::fs::write(
            &reexport_all,
            "export * from \"./Other\";\nexport const LOCAL = \"v1\";\n",
        )
        .unwrap();
        std::fs::write(
            &reexport_named,
            "export { NAMED } from \"./Other\";\nexport const LOCAL = \"v1\";\n",
        )
        .unwrap();
        std::fs::write(
            &ns_import,
            "import * as O from \"./Other\";\nexport const READ = () => O.NAMED + ':' + (O.default ? O.default.kind : 'NO_DEFAULT') + ':v1';\n",
        )
        .unwrap();
        std::fs::write(
            &def_import,
            "import Other from \"./Other\";\nexport const READ = () => (Other && Other.kind ? Other.kind : 'BAD:' + JSON.stringify(Other)) + ':v1';\n",
        )
        .unwrap();
        std::fs::write(
            &jsx_meta,
            "import { Text } from \"nsh\";\n\
             export default {\n\
               id: \"jsx-meta\",\n\
               editable: \"full\",\n\
               states: { Default: { props: { badge: () => <Text>badge-v1</Text> } } },\n\
             };\n",
        )
        .unwrap();
        std::fs::write(
            &entry,
            "import { mount, View } from \"nsh\";\n\
             import ReDef, { VER as V1 } from \"./src/ReexportDefault\";\n\
             import { OtherDef, VER as V2 } from \"./src/ReexportDefaultAs\";\n\
             import { NAMED as AllNamed, LOCAL as AllLocal } from \"./src/ReexportAll\";\n\
             import { NAMED as RNamed, LOCAL as RLocal } from \"./src/ReexportNamed\";\n\
             import { READ as NsRead } from \"./src/NsImport\";\n\
             import { READ as DefRead } from \"./src/DefImport\";\n\
             const previews = import.meta.glob(\"/**/*.meta.tsx\");\n\
             (globalThis as any).__probe = () => ({\n\
               reDef: ReDef && ReDef.kind ? ReDef.kind : 'BAD:' + JSON.stringify(ReDef),\n\
               reDefVer: V1,\n\
               reDefAs: OtherDef && OtherDef.kind ? OtherDef.kind : 'BAD:' + JSON.stringify(OtherDef),\n\
               reDefAsVer: V2,\n\
               all: AllNamed + ':' + AllLocal,\n\
               named: RNamed + ':' + RLocal,\n\
               ns: NsRead(),\n\
               def: DefRead(),\n\
             });\n\
             (globalThis as any).__meta = () => previews[\"/src/JsxMeta.meta.tsx\"]();\n\
             export function App() { return <View />; }\n\
             mount(App);\n",
        )
        .unwrap();

        let mut cache = HotCache::new().unwrap();
        let hot_opts = super::HotOptions {
            entry: entry.clone(),
            allow_design_modules: true,
            ..Default::default()
        };
        let mut prev = cache.bundle_with_options(&hot_opts, &[]).unwrap();
        let host = nsh_js::Host::new().unwrap();
        let (init, _) = prev.script();
        host.eval_source(&init).unwrap();

        let check = |host: &nsh_js::Host, label: &str| {
            host.eval_source("globalThis.__out = JSON.stringify(globalThis.__probe());")
                .unwrap();
            host.eval_source(&format!(
                "const p = JSON.parse(globalThis.__out);\n\
                 if (p.reDef !== 'other-default-v1') throw new Error('{label} reDef=' + p.reDef);\n\
                 if (p.reDefAs !== 'other-default-v1') throw new Error('{label} reDefAs=' + p.reDefAs);\n\
                 if (!p.all.startsWith('named-v1:')) throw new Error('{label} all=' + p.all);\n\
                 if (!p.named.startsWith('named-v1:')) throw new Error('{label} named=' + p.named);\n\
                 if (!p.ns.startsWith('named-v1:other-default-v1:')) throw new Error('{label} ns=' + p.ns);\n\
                 if (!p.def.startsWith('other-default-v1:')) throw new Error('{label} def=' + p.def);"
            ))
            .unwrap();
        };
        check(&host, "initial");

        let edits: Vec<(&str, &std::path::PathBuf, &str, &str, bool)> = vec![
            (
                "ReexportDefault",
                &reexport_default,
                "export { default } from \"./Other\";\nexport const VER = \"v2\";\n",
                "reDefVer:v2",
                false,
            ),
            (
                "ReexportDefaultAs",
                &reexport_default_as,
                "export { default as OtherDef } from \"./Other\";\nexport const VER = \"v2\";\n",
                "reDefAsVer:v2",
                false,
            ),
            (
                "ReexportAll",
                &reexport_all,
                "export * from \"./Other\";\nexport const LOCAL = \"v2\";\n",
                "all:named-v1:v2",
                true,
            ),
            (
                "ReexportNamed",
                &reexport_named,
                "export { NAMED } from \"./Other\";\nexport const LOCAL = \"v2\";\n",
                "named:named-v1:v2",
                true,
            ),
            (
                "NsImport",
                &ns_import,
                "import * as O from \"./Other\";\nexport const READ = () => O.NAMED + ':' + (O.default ? O.default.kind : 'NO_DEFAULT') + ':v2';\n",
                "ns:named-v1:other-default-v1:v2",
                false,
            ),
            (
                "DefImport",
                &def_import,
                "import Other from \"./Other\";\nexport const READ = () => (Other && Other.kind ? Other.kind : 'BAD:' + JSON.stringify(Other)) + ':v2';\n",
                "def:other-default-v1:v2",
                false,
            ),
        ];

        for (label, path, next_src, expect_kv, expect_fast_path) in edits {
            std::fs::write(path, next_src).unwrap();
            let next = cache
                .bundle_with_options(&hot_opts, std::slice::from_ref(path))
                .unwrap();
            let stats = cache.last_stats();
            assert_eq!(
                stats.single_module_fast_path, expect_fast_path,
                "{label}: unexpected fast_path={stats:?}"
            );
            let HotPatch::Update { code: patch, .. } = next.patch(&prev) else {
                panic!("{label}: expected HotPatch::Update");
            };
            host.eval_source(&patch).unwrap();
            check(&host, label);
            let (k, v) = expect_kv.split_once(':').unwrap();
            host.eval_source(&format!(
                "const p = globalThis.__probe();\n\
                 if (p['{k}'] !== '{v}') throw new Error('{label} expected {k}={v}, got ' + p['{k}'] + ' full=' + JSON.stringify(p));"
            ))
            .unwrap();
            prev = next;
        }

        // Single-object `*.meta.tsx` with JSX in state props stays on fast path without `__esModule`.
        std::fs::write(
            &jsx_meta,
            "import { Text } from \"nsh\";\n\
             export default {\n\
               id: \"jsx-meta\",\n\
               editable: \"styles\",\n\
               states: { Default: { props: { badge: () => <Text>badge-v2</Text> } } },\n\
             };\n",
        )
        .unwrap();
        let next = cache
            .bundle_with_options(&hot_opts, std::slice::from_ref(&jsx_meta))
            .unwrap();
        assert!(cache.last_stats().single_module_fast_path);
        let chunk = next
            .modules
            .iter()
            .find(|m| m.id.contains("JsxMeta"))
            .unwrap();
        assert!(
            !chunk.code.contains("__esModule"),
            "fast-path chunk must not inject __esModule:\n{}",
            chunk.code
        );
        let HotPatch::Update { code: patch, .. } = next.patch(&prev) else {
            panic!("JsxMeta: expected HotPatch::Update");
        };
        host.eval_source(&patch).unwrap();
        host.eval_source(
            "globalThis.__m = null; globalThis.__meta().then(m => { globalThis.__m = m && m.default ? m.default.editable + ':' + typeof m.default.states.Default.props.badge + ':' + Object.getOwnPropertyNames(m).join(',') : 'MISSING'; });",
        )
        .unwrap();
        host.run_jobs();
        host.eval_source(
            "if (globalThis.__m !== 'styles:function:default') throw new Error('JsxMeta=' + globalThis.__m);",
        )
        .unwrap();

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn incremental_hot_cache_relinks_when_importing_new_binding_from_same_module() {
        let dir = std::env::temp_dir().join(format!(
            "nsh-hot-cache-new-named-import-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "NewImportProbe" }"#).unwrap();

        let comps = dir.join("src/Comps.tsx");
        let meta = dir.join("src/Comps.meta.tsx");
        let entry = dir.join("App.tsx");

        std::fs::write(
            &comps,
            "import { Text } from \"nsh\";\n\
             export function Header() { return <Text>Header</Text>; }\n\
             export function Footer() { return <Text>Footer</Text>; }\n\
             export function unusedHelper() { return \"helper-ok\"; }\n\
             export const UNUSED_CONST = \"const-ok\";\n",
        )
        .unwrap();
        std::fs::write(
            &meta,
            "import { Header } from \"./Comps\";\n\
             export default [{ id: \"header\", component: Header }] as const;\n",
        )
        .unwrap();
        std::fs::write(
            &entry,
            "import { mount, View } from \"nsh\";\n\
             const previews = import.meta.glob(\"/**/*.meta.tsx\");\n\
             (globalThis as any).__meta = () => previews[\"/src/Comps.meta.tsx\"]();\n\
             export function App() { return <View />; }\n\
             mount(App);\n",
        )
        .unwrap();

        let mut cache = HotCache::new().unwrap();
        let hot_opts = super::HotOptions {
            entry: entry.clone(),
            allow_design_modules: true,
            ..Default::default()
        };
        let first = cache.bundle_with_options(&hot_opts, &[]).unwrap();
        let host = nsh_js::Host::new().unwrap();
        let (init, _) = first.script();
        host.eval_source(&init).unwrap();

        // Edit Comps.meta.tsx to ALSO import `Footer`, `unusedHelper`, and `UNUSED_CONST`
        // from `./Comps` (same module specifier, previously unimported exports).
        std::fs::write(
            &meta,
            "import { Header, Footer, unusedHelper, UNUSED_CONST } from \"./Comps\";\n\
             export default [\n\
               { id: \"header\", component: Header, tag: unusedHelper() + ':' + UNUSED_CONST },\n\
               { id: \"footer\", component: Footer },\n\
             ] as const;\n",
        )
        .unwrap();
        let next = cache
            .bundle_with_options(&hot_opts, std::slice::from_ref(&meta))
            .unwrap();
        assert!(
            !cache.last_stats().single_module_fast_path,
            "adding newly imported bindings from an existing specifier must relink the exporter"
        );
        let HotPatch::Update { code: patch, .. } = next.patch(&first) else {
            panic!("expected HotPatch::Update");
        };
        host.eval_source(&patch).unwrap();
        host.eval_source(
            "globalThis.__res = null; globalThis.__meta().then(m => { globalThis.__res = m && m.default ? m.default.map(x => x.id + ':' + typeof x.component + (x.tag ? ':' + x.tag : '')).join(',') : 'MISSING'; });",
        )
        .unwrap();
        host.run_jobs();
        host.eval_source(
            "if (globalThis.__res !== 'header:function:helper-ok:const-ok,footer:function') throw new Error('res=' + globalThis.__res);",
        )
        .unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nshm_side_effects_false_drops_unused_reexported_components_in_release_bundles() {
        let root =
            std::env::temp_dir().join(format!("nsh-bundler-side-effects-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("app");
        let pkg = root.join("acme-ui");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::create_dir_all(&app).unwrap();

        std::fs::write(
            pkg.join("src/Used.tsx"),
            "import { Text } from \"nsh\";\n\
             import \"./Kept\";\n\
             (globalThis as any).__used_init = \"USED_SIDE_EFFECT\";\n\
             export function UsedWidget() { return <Text>Used</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("src/Unused.tsx"),
            "import { Text } from \"nsh\";\n\
             (globalThis as any).__unused_init = \"UNUSED_SIDE_EFFECT_MARKER\";\n\
             export function UnusedWidget() { return <Text>Unused</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("src/Kept.tsx"),
            "(globalThis as any).__kept_init = \"KEPT_BY_ARRAY_MARKER\";\n\
             export const keptTag = 1;\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("src/index.tsx"),
            "export { UsedWidget } from \"./Used\";\n\
             export { UnusedWidget } from \"./Unused\";\n\
             export { keptTag } from \"./Kept\";\n",
        )
        .unwrap();
        std::fs::write(app.join("nsh.json"), r#"{ "name": "SideEffectsApp" }"#).unwrap();
        let entry = app.join("App.tsx");
        std::fs::write(
            &entry,
            "import { mount } from \"nsh\";\n\
             import { UsedWidget } from \"acme-ui\";\n\
             export function App() { return <UsedWidget />; }\n\
             mount(App);\n",
        )
        .unwrap();

        // 1. Without `"sideEffects": false`, Rolldown conservatively keeps Unused.tsx's top-level side effect.
        std::fs::write(
            pkg.join("nsh.json"),
            r#"{ "name": "acme-ui", "version": "1.0.0", "exports": { "acme-ui": "src/index.tsx" } }"#,
        )
        .unwrap();
        std::fs::write(
            app.join(crate::nshm::LOCK),
            r#"{ "version": 2, "packages": [
                { "name": "acme-ui", "path": "../acme-ui", "exports": { "acme-ui": "src/index.tsx" } }
            ] }"#,
        )
        .unwrap();
        let baseline = bundle(&BundleOptions {
            entry: entry.clone(),
            minify: false,
            ..Default::default()
        })
        .unwrap();
        assert!(
            baseline.code.contains("UNUSED_SIDE_EFFECT_MARKER"),
            "without sideEffects: false, top-level side effect should be preserved:\n{}",
            baseline.code
        );

        // 2. With `"sideEffects": false` in `nsh.json`, release bundling drops Unused.tsx completely.
        std::fs::write(
            pkg.join("nsh.json"),
            r#"{ "name": "acme-ui", "version": "1.0.0", "exports": { "acme-ui": "src/index.tsx" }, "sideEffects": false }"#,
        )
        .unwrap();
        let shaken = bundle(&BundleOptions {
            entry: entry.clone(),
            minify: false,
            ..Default::default()
        })
        .unwrap();
        assert!(shaken.code.contains("USED_SIDE_EFFECT"), "{}", shaken.code);
        assert!(
            !shaken.code.contains("UNUSED_SIDE_EFFECT_MARKER"),
            "sideEffects: false should drop unimported re-export:\n{}",
            shaken.code
        );
        assert!(
            !shaken.code.contains("KEPT_BY_ARRAY_MARKER"),
            "sideEffects: false should drop Kept.tsx too:\n{}",
            shaken.code
        );

        // 3. With `"sideEffects": ["./src/Kept.tsx"]`, Kept.tsx is retained while Unused.tsx is dropped.
        std::fs::write(
            pkg.join("nsh.json"),
            r#"{ "name": "acme-ui", "version": "1.0.0", "exports": { "acme-ui": "src/index.tsx" }, "sideEffects": ["./src/Kept.tsx"] }"#,
        )
        .unwrap();
        let selective = bundle(&BundleOptions {
            entry: entry.clone(),
            minify: false,
            ..Default::default()
        })
        .unwrap();
        assert!(
            selective.code.contains("KEPT_BY_ARRAY_MARKER"),
            "file listed in sideEffects array should be kept:\n{}",
            selective.code
        );
        assert!(
            !selective.code.contains("UNUSED_SIDE_EFFECT_MARKER"),
            "file omitted from sideEffects array should be dropped:\n{}",
            selective.code
        );

        // 4. Hot bundles leave tree-shaking disabled (`treeshake: false`).
        let mut cache = HotCache::new().unwrap();
        let hot = cache.bundle(&entry, None, &[], None, &[]).unwrap();
        let (init, _) = hot.script();
        assert!(
            init.contains("UNUSED_SIDE_EFFECT_MARKER"),
            "hot bundle must keep treeshake: false"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod design_isolation_and_build_config {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nsh-design-guard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundle_and_bundle_hot_refuse_design_and_meta_imports_when_disallowed() {
        let dir = temp_dir("refuse");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "GuardApp" }"#).unwrap();
        std::fs::write(
            dir.join("Foo.design.ts"),
            "export const DESIGN_SECRET = 'design-only-secret';\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Card.meta.tsx"),
            "export default { id: 'card', title: 'Card' };\n",
        )
        .unwrap();

        for (label, import_stmt, expected_file) in [
            (
                "explicit design.ts",
                r#"import { DESIGN_SECRET } from "./Foo.design.ts"; console.log(DESIGN_SECRET);"#,
                "Foo.design.ts",
            ),
            (
                "extensionless design",
                r#"import { DESIGN_SECRET } from "./Foo.design"; console.log(DESIGN_SECRET);"#,
                "Foo.design.ts",
            ),
            (
                "explicit meta.tsx",
                r#"import meta from "./Card.meta.tsx"; console.log(meta);"#,
                "Card.meta.tsx",
            ),
            (
                "extensionless meta",
                r#"import meta from "./Card.meta"; console.log(meta);"#,
                "Card.meta.tsx",
            ),
            (
                "uppercase extension",
                r#"import { DESIGN_SECRET } from "./Foo.DESIGN.TS"; console.log(DESIGN_SECRET);"#,
                "DESIGN.TS",
            ),
        ] {
            let entry = dir.join("App.ts");
            std::fs::write(&entry, format!("{import_stmt}\n")).unwrap();

            let err = bundle(&BundleOptions {
                entry: entry.clone(),
                ..Default::default()
            })
            .unwrap_err()
            .plain;
            assert!(
                err.contains("App.ts")
                    && err.contains(expected_file)
                    && err.contains("App.design.ts"),
                "{label}: bundle() error should name importer, file, and App.design.ts:\n{err}"
            );

            let hot_err = bundle_hot(&entry, &[]).unwrap_err().plain;
            assert!(
                hot_err.contains("App.ts")
                    && hot_err.contains(expected_file)
                    && hot_err.contains("App.design.ts"),
                "{label}: bundle_hot() error should name importer, file, and App.design.ts:\n{hot_err}"
            );
        }

        // Alias pointing to a design file is also caught in load().
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "name": "GuardApp", "resolve": { "alias": { "@mock": "./Foo.design.ts" } } }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("App.ts"),
            "import { DESIGN_SECRET } from \"@mock\";\nconsole.log(DESIGN_SECRET);\n",
        )
        .unwrap();
        let alias_err = bundle(&BundleOptions {
            entry: dir.join("App.ts"),
            ..Default::default()
        })
        .unwrap_err()
        .plain;
        assert!(
            alias_err.contains("Foo.design.ts") && alias_err.contains("App.design.ts"),
            "aliased design import should be refused:\n{alias_err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn design_imports_succeed_when_allowed_or_strict_isolation_disabled() {
        let dir = temp_dir("allow");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "GuardAllow" }"#).unwrap();
        std::fs::write(
            dir.join("Foo.design.ts"),
            "export const DESIGN_VAL = 'design-ok';\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Card.meta.tsx"),
            "export default { id: 'card-meta' };\n",
        )
        .unwrap();
        let entry = dir.join("App.ts");
        std::fs::write(
            &entry,
            "import { DESIGN_VAL } from \"./Foo.design.ts\";\n\
             import meta from \"./Card.meta.tsx\";\n\
             console.log(DESIGN_VAL, meta.id);\n",
        )
        .unwrap();

        // 1. Succeeds when allow_design_modules = true (nsh test / NSH_DESIGN_SOCKET).
        let prod_allowed = bundle(&BundleOptions {
            entry: entry.clone(),
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap();
        assert!(prod_allowed.code.contains("design-ok"));
        assert!(prod_allowed.code.contains("card-meta"));

        let hot_allowed = bundle_hot_with_options(&HotOptions {
            entry: entry.clone(),
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap();
        assert!(
            hot_allowed
                .modules
                .iter()
                .any(|m| m.id.contains("Foo.design"))
        );

        // 2. Succeeds when nsh.json sets strictDesignIsolation: false even with allow_design_modules = false.
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "name": "GuardAllow", "build": { "strictDesignIsolation": false } }"#,
        )
        .unwrap();
        let prod_relaxed = bundle(&BundleOptions {
            entry: entry.clone(),
            allow_design_modules: false,
            ..Default::default()
        })
        .unwrap();
        assert!(prod_relaxed.code.contains("design-ok"));
        let hot_relaxed = bundle_hot(&entry, &[]).unwrap();
        assert!(
            hot_relaxed
                .modules
                .iter()
                .any(|m| m.id.contains("Foo.design"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unimported_sibling_design_file_emits_zero_bytes_in_bundle() {
        let dir = temp_dir("sibling-zero");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "SiblingZero" }"#).unwrap();
        std::fs::write(
            dir.join("Foo.ts"),
            "export const PROD_LABEL = 'production-only-label';\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Foo.design.ts"),
            "export const DESIGN_MARKER = 'UNIQUE_DESIGN_ONLY_MARKER_998877';\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("App.ts"),
            "import { PROD_LABEL } from \"./Foo\";\nconsole.log(PROD_LABEL);\n",
        )
        .unwrap();

        let out = bundle(&BundleOptions {
            entry: dir.join("App.ts"),
            minify: true,
            ..Default::default()
        })
        .unwrap();
        assert!(out.code.contains("production-only-label"));
        assert!(
            !out.code.contains("UNIQUE_DESIGN_ONLY_MARKER_998877"),
            "unimported sibling design file must emit zero bytes:\n{}",
            out.code
        );
        assert!(
            !out.watch_files
                .iter()
                .any(|p| p.to_string_lossy().contains("Foo.design")),
            "unimported sibling design file should not be in watch_files"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nsh_json_build_section_parses_and_applies_treeshake_and_minify() {
        let dir = temp_dir("build-config");
        std::fs::write(
            dir.join("helper.ts"),
            "export const USED_EXPORT = 'kept-value';\n\
             export const UNUSED_EXPORT = 'DEAD_CODE_MARKER_XYZ';\n\
             const unusedObj = { prop: 'DEAD_PROP_READ_MARKER' };\n\
             const _read = unusedObj.prop;\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("App.ts"),
            "import { USED_EXPORT } from \"./helper\";\n\
             function verboseFunctionNameForMinifyCheck(longParameterName: string) {\n\
               return longParameterName + ':' + USED_EXPORT;\n\
             }\n\
             console.log(verboseFunctionNameForMinifyCheck('hello'));\n",
        )
        .unwrap();

        // 1. Legacy integer `"build": 1` parses as default BuildSetup.
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "B", "build": 1 }"#).unwrap();
        assert_eq!(BuildSetup::read(&dir).unwrap(), BuildSetup::default());

        // 2. Boolean shorthands for `treeshake`.
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "build": { "treeshake": false, "minify": false, "strictDesignIsolation": false } }"#,
        )
        .unwrap();
        assert_eq!(
            BuildSetup::read(&dir).unwrap(),
            BuildSetup {
                treeshake: TreeshakeMode::Off,
                minify: false,
                strict_design_isolation: false,
            }
        );

        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "build": { "treeshake": true } }"#,
        )
        .unwrap();
        assert_eq!(
            BuildSetup::read(&dir).unwrap().treeshake,
            TreeshakeMode::Recommended
        );

        // 3. `treeshake: "off"` retains unused exports; `minify: false` prevents minification even when options.minify is true.
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "build": { "treeshake": "off", "minify": false } }"#,
        )
        .unwrap();
        let off = bundle(&BundleOptions {
            entry: dir.join("App.ts"),
            minify: true,
            ..Default::default()
        })
        .unwrap();
        assert!(
            off.code.contains("DEAD_CODE_MARKER_XYZ"),
            "treeshake: off should keep unused export:\n{}",
            off.code
        );
        assert!(
            off.code.contains("verboseFunctionNameForMinifyCheck"),
            "minify: false in nsh.json should keep unminified identifier:\n{}",
            off.code
        );

        // 4. `treeshake: "recommended"` strips unused export and minifies when options.minify is true.
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "build": { "treeshake": "recommended", "minify": true } }"#,
        )
        .unwrap();
        let recommended = bundle(&BundleOptions {
            entry: dir.join("App.ts"),
            minify: true,
            ..Default::default()
        })
        .unwrap();
        assert!(
            !recommended.code.contains("DEAD_CODE_MARKER_XYZ"),
            "treeshake: recommended should strip unused export:\n{}",
            recommended.code
        );
        assert!(
            !recommended
                .code
                .contains("verboseFunctionNameForMinifyCheck"),
            "minify: true should mangle long function name:\n{}",
            recommended.code
        );

        // 5. `treeshake: "smallest"` strips unused property read too and preserves app prologue.
        std::fs::write(
            dir.join("nsh.json"),
            r#"{ "name": "SmallestApp", "build": { "treeshake": "smallest", "minify": false } }"#,
        )
        .unwrap();
        let smallest = bundle(&BundleOptions {
            entry: dir.join("App.ts"),
            minify: true,
            ..Default::default()
        })
        .unwrap();
        assert!(
            !smallest.code.contains("DEAD_CODE_MARKER_XYZ"),
            "treeshake: smallest should strip unused export:\n{}",
            smallest.code
        );
        assert!(
            !smallest.code.contains("DEAD_PROP_READ_MARKER"),
            "treeshake: smallest should strip unused property read:\n{}",
            smallest.code
        );
        assert!(
            smallest.code.contains("SmallestApp"),
            "treeshake: smallest must keep virtual:nsh-app prologue:\n{}",
            smallest.code
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod design_resilient_tests {
    use std::path::PathBuf;

    use nsh_core::element::description::{ExportDescription, ExportKind, SetDescription};

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nsh-design-resilient-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tinto_primitives_set() -> SetDescription {
        SetDescription {
            specifier: "tinto/primitives".into(),
            entry: 0,
            exports: vec![
                ExportDescription {
                    name: "Row".into(),
                    kind: ExportKind::Component,
                },
                ExportDescription {
                    name: "Col".into(),
                    kind: ExportKind::Component,
                },
            ],
            declarations: String::new(),
            reexported_values: Vec::new(),
            reexported_types: Vec::new(),
            native_values: Vec::new(),
            assets: Vec::new(),
            undocumented: Vec::new(),
            class_extensions: Vec::new(),
            class_types: Vec::new(),
            component_types: Vec::new(),
            primitives: Vec::new(),
        }
    }

    #[test]
    fn resilient_broken_jsx_in_lazy_meta_isolates_and_recovers_via_hot_cache() {
        let dir = temp_dir("broken-jsx");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "ResilientApp" }"#).unwrap();
        let good_path = dir.join("Good.meta.tsx");
        let broken_path = dir.join("Broken.meta.tsx");
        let stage_path = dir.join("Stage.tsx");

        std::fs::write(
            &good_path,
            "import { Text, View } from \"nsh\";\n\
             export default function GoodCard() { return <View><Text>healthy-v1</Text></View>; }\n",
        )
        .unwrap();
        std::fs::write(
            &broken_path,
            "import { Text, View } from \"nsh\";\n\
             export function BrokenCard() { return <View><Text>unclosed\n",
        )
        .unwrap();
        std::fs::write(
            &stage_path,
            "export const loaders = {\n\
               good: () => import(\"./Good.meta.tsx\"),\n\
               broken: () => import(\"./Broken.meta.tsx\"),\n\
             };\n",
        )
        .unwrap();

        let opts = HotOptions {
            entry: stage_path.clone(),
            allow_design_modules: true,
            ..Default::default()
        };
        let mut cache = HotCache::new().unwrap();

        // 1. Initial build succeeds despite broken JSX in Broken.meta.tsx.
        let b1 = cache.bundle_with_options(&opts, &[]).unwrap();
        let good_mod = b1
            .modules
            .iter()
            .find(|m| m.id.contains("Good.meta"))
            .expect("Good.meta chunk");
        assert!(good_mod.code.contains("healthy-v1"), "{}", good_mod.code);
        assert!(
            !good_mod.code.contains("[nsh-design-compile-error]"),
            "{}",
            good_mod.code
        );

        let broken_mod = b1
            .modules
            .iter()
            .find(|m| m.id.contains("Broken.meta"))
            .expect("Broken.meta chunk");
        assert!(
            broken_mod.code.contains("function __nshDesignCompileError()"),
            "{}",
            broken_mod.code
        );
        assert!(
            broken_mod
                .code
                .contains("[nsh-design-compile-error] Broken.meta.tsx:"),
            "{}",
            broken_mod.code
        );
        assert!(
            broken_mod.code.contains("BrokenCard"),
            "scanned named export should be re-exported on stub:\n{}",
            broken_mod.code
        );

        // 2. Break Good.meta.tsx via single-module hot update: fast path must fall
        //    back cleanly instead of aborting with Err, and must not leave a stale
        //    healthy TransformCache entry behind.
        let healthy_v1 = std::fs::read_to_string(&good_path).unwrap();
        std::fs::write(
            &good_path,
            "import { Text, View } from \"nsh\";\n\
             export default function GoodCard() { return <View><Text>mid-edit\n",
        )
        .unwrap();
        let b2 = cache
            .bundle_with_options(&opts, std::slice::from_ref(&good_path))
            .unwrap();
        let good_broken = b2
            .modules
            .iter()
            .find(|m| m.id.contains("Good.meta"))
            .expect("Good.meta broken chunk");
        assert!(
            good_broken
                .code
                .contains("[nsh-design-compile-error] Good.meta.tsx:"),
            "{}",
            good_broken.code
        );

        // 3. Revert Good.meta.tsx to exact previous healthy bytes: must recover
        //    immediately (proving no stale cache/fast-path return of stubbed prev_hot).
        std::fs::write(&good_path, &healthy_v1).unwrap();
        let b3 = cache
            .bundle_with_options(&opts, std::slice::from_ref(&good_path))
            .unwrap();
        let good_recovered = b3
            .modules
            .iter()
            .find(|m| m.id.contains("Good.meta"))
            .expect("Good.meta recovered chunk");
        assert!(
            good_recovered.code.contains("healthy-v1")
                && !good_recovered.code.contains("[nsh-design-compile-error]"),
            "{}",
            good_recovered.code
        );

        // 4. Fix Broken.meta.tsx: recovers immediately to real compiled component.
        std::fs::write(
            &broken_path,
            "import { Text, View } from \"nsh\";\n\
             export function BrokenCard() { return <View><Text>recovered-marker</Text></View>; }\n",
        )
        .unwrap();
        let b4 = cache
            .bundle_with_options(&opts, std::slice::from_ref(&broken_path))
            .unwrap();
        let broken_fixed = b4
            .modules
            .iter()
            .find(|m| m.id.contains("Broken.meta"))
            .expect("Broken.meta fixed chunk");
        assert!(
            broken_fixed.code.contains("recovered-marker")
                && !broken_fixed.code.contains("[nsh-design-compile-error]"),
            "{}",
            broken_fixed.code
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resilient_invalid_native_import_isolates_without_aborting_bundle() {
        let dir = temp_dir("invalid-native");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "NativeIsoApp" }"#).unwrap();
        std::fs::write(
            dir.join("Good.meta.tsx"),
            "import { Text } from \"nsh\";\nexport default function Good() { return <Text>ok</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("BadNative.meta.tsx"),
            "import { Stack } from \"tinto/primitives\";\n\
             export function BadPanel() { return <Stack />; }\n",
        )
        .unwrap();
        let stage = dir.join("Stage.tsx");
        std::fs::write(
            &stage,
            "export const loaders = {\n\
               good: () => import(\"./Good.meta.tsx\"),\n\
               bad: () => import(\"./BadNative.meta.tsx\"),\n\
             };\n",
        )
        .unwrap();

        let ui_sets = vec![tinto_primitives_set()];
        let hot = bundle_hot_with_options(&HotOptions {
            entry: stage,
            ui_sets,
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap();

        let good_mod = hot
            .modules
            .iter()
            .find(|m| m.id.contains("Good.meta"))
            .expect("Good.meta");
        assert!(!good_mod.code.contains("[nsh-design-compile-error]"));

        let bad_mod = hot
            .modules
            .iter()
            .find(|m| m.id.contains("BadNative.meta"))
            .expect("BadNative.meta");
        assert!(
            bad_mod
                .code
                .contains("[nsh-design-compile-error] BadNative.meta.tsx:")
                && bad_mod.code.contains("Stack")
                && bad_mod.code.contains("BadPanel"),
            "{}",
            bad_mod.code
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resilient_unresolved_relative_import_stubs_and_recovers_on_file_creation() {
        let dir = temp_dir("missing-rel");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "MissingRelApp" }"#).unwrap();
        std::fs::write(
            dir.join("Good.meta.tsx"),
            "import { Text } from \"nsh\";\nexport default function Good() { return <Text>good-ok</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Card.meta.tsx"),
            "import { View } from \"nsh\";\n\
             import { FutureBadge } from \"./FutureBadge\";\n\
             export default function Card() { return <View><FutureBadge /></View>; }\n",
        )
        .unwrap();
        let stage = dir.join("Stage.tsx");
        std::fs::write(
            &stage,
            "export const loaders = {\n\
               good: () => import(\"./Good.meta.tsx\"),\n\
               card: () => import(\"./Card.meta.tsx\"),\n\
             };\n",
        )
        .unwrap();

        let opts = HotOptions {
            entry: stage,
            allow_design_modules: true,
            ..Default::default()
        };
        let mut cache = HotCache::new().unwrap();

        // 1. FutureBadge.tsx does not exist yet -> isolated via \0nsh-missing: stub.
        let b1 = cache.bundle_with_options(&opts, &[]).unwrap();
        let missing_chunk = b1
            .modules
            .iter()
            .find(|m| m.embedded && m.code.contains("[nsh-design-missing-module]"))
            .expect("expected virtual missing-module stub chunk");
        assert!(
            missing_chunk
                .code
                .contains("[nsh-design-missing-module] ./FutureBadge (imported by Card.meta.tsx)"),
            "{}",
            missing_chunk.code
        );
        assert!(
            missing_chunk.code.contains("FutureBadge"),
            "{}",
            missing_chunk.code
        );
        assert!(
            b1.modules
                .iter()
                .any(|m| m.id.contains("Good.meta") && m.code.contains("good-ok"))
        );

        // 2. Create FutureBadge.tsx on disk and rebuild -> resolves to real module.
        let future_badge = dir.join("FutureBadge.tsx");
        std::fs::write(
            &future_badge,
            "import { Text } from \"nsh\";\n\
             export function FutureBadge() { return <Text>real-badge-ok</Text>; }\n",
        )
        .unwrap();
        let b2 = cache
            .bundle_with_options(&opts, std::slice::from_ref(&future_badge))
            .unwrap();
        assert!(
            !b2.modules
                .iter()
                .any(|m| m.code.contains("[nsh-design-missing-module]")),
            "missing-module stub should disappear once FutureBadge.tsx exists"
        );
        assert!(
            b2.modules
                .iter()
                .any(|m| m.id.contains("FutureBadge") && m.code.contains("real-badge-ok")),
            "real FutureBadge chunk should be bundled"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resilient_barrel_reexport_keeps_healthy_siblings_working() {
        let dir = temp_dir("barrel");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "BarrelApp" }"#).unwrap();
        std::fs::write(
            dir.join("Broken.tsx"),
            "import { View } from \"nsh\";\nexport function Broken() { return <View><unclosed\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Healthy.tsx"),
            "import { Text } from \"nsh\";\nexport function Healthy() { return <Text>sibling-ok</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("index.tsx"),
            "export { Broken } from \"./Broken\";\nexport { Healthy } from \"./Healthy\";\n",
        )
        .unwrap();
        let stage = dir.join("Stage.tsx");
        std::fs::write(
            &stage,
            "import { Broken, Healthy } from \"./index.tsx\";\nconsole.log(Broken, Healthy);\n",
        )
        .unwrap();

        let hot = bundle_hot_with_options(&HotOptions {
            entry: stage,
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap();
        assert!(
            hot.modules
                .iter()
                .any(|m| m.id.contains("Healthy") && m.code.contains("sibling-ok"))
        );
        let broken_mod = hot
            .modules
            .iter()
            .find(|m| m.id.contains("Broken"))
            .expect("Broken chunk");
        assert!(
            broken_mod.code.contains("[nsh-design-compile-error]")
                && broken_mod.code.contains("const Broken = __nshDesignCompileError")
                && broken_mod.code.contains("exports.Broken = Broken"),
            "{}",
            broken_mod.code
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resilient_never_stubs_entry_files_or_composition_roots() {
        let dir = temp_dir("entry-protected");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "EntryProtectedApp" }"#).unwrap();

        // 1. Broken entry Stage.tsx fails hard even with allow_design_modules = true.
        let stage = dir.join("Stage.tsx");
        std::fs::write(&stage, "export default function Stage() { return <View><Text>broken\n")
            .unwrap();
        let err = bundle_hot_with_options(&HotOptions {
            entry: stage.clone(),
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap_err();
        assert!(!err.plain.is_empty());

        // 2. Broken App.design.ts composition root imported by Stage.tsx fails hard.
        std::fs::write(&stage, "import \"./App.design.ts\";\n").unwrap();
        std::fs::write(dir.join("App.design.ts"), "export const x = (\n").unwrap();
        let err = bundle_hot_with_options(&HotOptions {
            entry: stage.clone(),
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.plain.contains("App.design.ts"), "{}", err.plain);

        // 3. Broken App.ts composition root imported by Stage.tsx fails hard.
        std::fs::write(&stage, "import \"./App.ts\";\n").unwrap();
        std::fs::write(dir.join("App.ts"), "export const x = (\n").unwrap();
        let err = bundle_hot_with_options(&HotOptions {
            entry: stage,
            allow_design_modules: true,
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.plain.contains("App.ts"), "{}", err.plain);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resilient_strict_safety_gate_fails_fast_when_not_design_hot() {
        let dir = temp_dir("safety-gate");
        std::fs::write(dir.join("nsh.json"), r#"{ "name": "StrictGateApp" }"#).unwrap();
        let stage = dir.join("App.tsx");
        let ui_sets = vec![tinto_primitives_set()];

        for (label, child_code) in [
            (
                "broken JSX",
                "import { View } from \"nsh\";\nexport default function C() { return <View><Text>unclosed\n",
            ),
            (
                "invalid native export",
                "import { Stack } from \"tinto/primitives\";\nexport default function C() { return <Stack />;\n}\n",
            ),
            (
                "unresolved relative import",
                "import { FutureBadge } from \"./FutureBadge\";\nexport default function C() { return FutureBadge(); }\n",
            ),
            (
                "unknown nsh/ builtin",
                "import { Nope } from \"nsh/nonexistent\";\nexport default function C() { return Nope(); }\n",
            ),
        ] {
            std::fs::write(dir.join("Child.tsx"), child_code).unwrap();
            std::fs::write(
                &stage,
                "export const load = () => import(\"./Child.tsx\");\n",
            )
            .unwrap();

            // 1. Hot build with allow_design_modules: false (normal `nsh dev`/`nsh run`) MUST fail.
            let hot_disallowed = bundle_hot_with_options(&HotOptions {
                entry: stage.clone(),
                ui_sets: ui_sets.clone(),
                allow_design_modules: false,
                ..Default::default()
            });
            assert!(
                hot_disallowed.is_err(),
                "{label}: hot build with allow_design_modules=false must fail hard"
            );

            // 2. Release/prod bundle() with allow_design_modules: false MUST fail.
            let release = bundle(&BundleOptions {
                entry: stage.clone(),
                ui_sets: ui_sets.clone(),
                allow_design_modules: false,
                ..Default::default()
            });
            assert!(
                release.is_err(),
                "{label}: release bundle() must fail hard"
            );

            // 3. Non-hot bundle() with allow_design_modules: true (`nsh test`) MUST fail.
            let nsh_test = bundle(&BundleOptions {
                entry: stage.clone(),
                ui_sets: ui_sets.clone(),
                allow_design_modules: true,
                ..Default::default()
            });
            assert!(
                nsh_test.is_err(),
                "{label}: non-hot bundle() with allow_design_modules=true (nsh test) must fail hard"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
