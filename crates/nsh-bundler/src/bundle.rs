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
    ChunkFilenamesOutputOption, CodeSplittingMode, ExperimentalOptions, Output, SanitizeFilename,
    ScanMode,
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

/// The text of `dir`'s `nsh.json`: `None` only when it is absent.
fn config_text(dir: &std::path::Path) -> Result<Option<String>, BundleError> {
    crate::app_dir::read_optional(&dir.join("nsh.json"))
        .map_err(|e| BundleError::other(format!("nsh.json: {e}")))
}

/// The `"capabilities"` of the `nsh.json` in `dir` (the app's), checked.
pub fn capabilities(
    dir: &std::path::Path,
) -> Result<Option<nsh_core::access::Capabilities>, BundleError> {
    let Some(text) = config_text(dir)? else {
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
    let Some(text) = config_text(dir)? else {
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
    let Some(text) = config_text(dir)? else {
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
    let Some(text) = config_text(dir)? else {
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
    let Some(text) = config_text(dir)? else {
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
pub(crate) struct ResolveSetup {
    /// The export conditions of npm packages (`None`: `browser`).
    pub(crate) conditions: Option<Vec<String>>,
    /// Specifiers replaced: by a path or another specifier (`None`: an
    /// empty module).
    pub(crate) alias: Vec<(String, Vec<Option<String>>)>,
    /// The Rust modules of the app's nshm (`nsh.lock`,
    /// [`crate::nshm::modules`]): package and specifier.
    pub(crate) nshm_modules: Vec<(String, String)>,
    /// The `"sideEffects"` rules of the app's TSX nshm (`nsh.lock` / `nsh.json`,
    /// [`crate::nshm::side_effects`]): normalized root directory and setting.
    nshm_side_effects: Vec<(String, crate::nshm::SideEffects)>,
    /// Hybrid native+TSX modules: specifiers served by both a native UI set
    /// (`modules`) and a TSX `nshm` export entry.
    hybrids: std::collections::BTreeMap<String, plugin::HybridModule>,
}

impl ResolveSetup {
    pub(crate) fn read(dir: &std::path::Path) -> Result<Self, BundleError> {
        let Some(text) = config_text(dir)? else {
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

    /// The TSX the app's nshm export (`nsh.lock`, [`crate::nshm`]),
    /// imported by their specifiers as the app's own modules are; an alias
    /// of `nsh.json` `"resolve"` wins.
    pub(crate) fn with_nshm(self, dir: &std::path::Path) -> Result<Self, BundleError> {
        self.with_nshm_inner(dir, None)
    }

    /// Like [`Self::with_nshm`], registering specifiers that also match a
    /// native UI set in `modules` under `self.hybrids` instead of `self.alias`
    /// so `NshPlugin` merges both under one specifier.
    fn with_nshm_modules(
        self,
        dir: &std::path::Path,
        modules: &compile::NativeModules,
    ) -> Result<Self, BundleError> {
        self.with_nshm_inner(dir, Some(modules))
    }

    fn with_nshm_inner(
        mut self,
        dir: &std::path::Path,
        modules: Option<&compile::NativeModules>,
    ) -> Result<Self, BundleError> {
        for (specifier, file) in crate::nshm::exports(dir).map_err(BundleError::other)? {
            if self.alias.iter().any(|(from, _)| *from == specifier) {
                continue;
            }
            if let Some(modules) = modules.filter(|m| m.contains(&specifier)) {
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
    if let Some(text) = config_text(dir)? {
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
        let Some(text) = config_text(dir)? else {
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
    let Some(text) = config_text(dir)? else {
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
    let resolve = ResolveSetup::read(&app)?.with_nshm_modules(&app, &base_modules)?;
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
            allow_design_modules: options.allow_design_modules,
            strict_design_isolation: build.strict_design_isolation,
            asset_prefix: options
                .extension
                .as_ref()
                .map(|id| format!("ext/{id}/"))
                .unwrap_or_default(),
            transform_cache: None,
            theme_gen: 0,
            incremental_deps: None,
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
    // The build has already read and checked `nsh.json`; this lookup only
    // adds the theme file it names to the watch list.
    if let Ok(Some(config)) = crate::app_dir::read_optional(&dir.join("nsh.json"))
        && let Ok(config) = serde_json::from_str::<serde_json::Value>(&config)
        && let Some(theme) = config.get("theme").and_then(|v| v.as_str())
        && let Ok(path) = dunce::canonicalize(dir.join(theme))
    {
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
    searched_globs_from(std::mem::take(&mut *globs.lock().expect("globs lock")), app)
}

fn searched_globs_from(
    mut all: Vec<crate::GlobDir>,
    app: &std::path::Path,
) -> (Vec<crate::GlobDir>, Vec<crate::GlobDir>) {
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

/// Whether `code` imports or requires `host` from `nsh` (ESM named or
/// namespace imports, minified or not, and CommonJS `require("nsh")`
/// bindings including Rolldown's `__toESM` interop wrapper) and invokes
/// its `call` or `post` method.
fn calls_host(code: &str) -> bool {
    host_calls::calls_host(code)
}

mod host_calls {
    use std::collections::HashSet;

    use oxc::{
        allocator::Allocator,
        ast::ast::{
            AssignmentExpression, AssignmentOperator, AssignmentTarget,
            AssignmentTargetMaybeDefault, AssignmentTargetProperty, BindingPattern, CallExpression,
            ChainElement, Expression, IdentifierReference, ImportDeclarationSpecifier,
            ObjectAssignmentTarget, Program, PropertyKey, Statement, VariableDeclarator,
        },
        ast_visit::{Visit, walk},
        parser::Parser,
        semantic::{Scoping, SemanticBuilder},
        span::SourceType,
        syntax::symbol::SymbolId,
    };

    pub(super) fn calls_host(code: &str) -> bool {
        // Fast path: any static call to `nsh`'s `host.call` / `host.post`
        // spells `"nsh"`, `"host"`, and either `"call"` or `"post"`.
        if !code.contains("nsh")
            || !code.contains("host")
            || (!code.contains("call") && !code.contains("post"))
        {
            return false;
        }
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, code, SourceType::mjs()).parse();
        let scoping = SemanticBuilder::new()
            .build(&parsed.program)
            .semantic
            .into_scoping();
        let mut detector = Detector::new(&scoping);
        detector.collect_imports(&parsed.program);
        loop {
            let before = detector.binding_count();
            BindingPass(&mut detector).visit_program(&parsed.program);
            if detector.binding_count() == before {
                break;
            }
        }
        CallPass(&mut detector).visit_program(&parsed.program);
        detector.found
    }

    struct Detector<'s> {
        scoping: &'s Scoping,
        /// Bindings holding the `"nsh"` module namespace object.
        nsh_ns: HashSet<SymbolId>,
        /// Bindings holding `"nsh"`'s exported `host` object.
        host_syms: HashSet<SymbolId>,
        /// Bindings holding `host.call` or `host.post`.
        host_method_syms: HashSet<SymbolId>,
        found: bool,
    }

    impl<'s> Detector<'s> {
        fn new(scoping: &'s Scoping) -> Self {
            Self {
                scoping,
                nsh_ns: HashSet::new(),
                host_syms: HashSet::new(),
                host_method_syms: HashSet::new(),
                found: false,
            }
        }

        fn binding_count(&self) -> usize {
            self.nsh_ns.len() + self.host_syms.len() + self.host_method_syms.len()
        }

        fn resolved(&self, reference: &IdentifierReference<'_>) -> Option<SymbolId> {
            reference
                .reference_id
                .get()
                .and_then(|id| self.scoping.get_reference(id).symbol_id())
        }

        fn collect_imports(&mut self, program: &Program<'_>) {
            for statement in &program.body {
                let Statement::ImportDeclaration(import) = statement else {
                    continue;
                };
                if import.source.value.as_str() != "nsh" {
                    continue;
                }
                for specifier in import.specifiers.iter().flatten() {
                    match specifier {
                        ImportDeclarationSpecifier::ImportSpecifier(s)
                            if s.imported.name().as_str() == "host" =>
                        {
                            if let Some(sym) = s.local.symbol_id.get() {
                                self.host_syms.insert(sym);
                            }
                        }
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                            if let Some(sym) = s.local.symbol_id.get() {
                                self.nsh_ns.insert(sym);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        fn is_nsh_call(&self, call: &CallExpression<'_>) -> bool {
            // `require("nsh")` where `require` is not shadowed locally.
            if let Expression::Identifier(id) = unwrap_expr(&call.callee)
                && id.name == "require"
                && self.resolved(id).is_none()
            {
                return call
                    .arguments
                    .first()
                    .and_then(|arg| arg.as_expression())
                    .and_then(spelled_str)
                    == Some("nsh");
            }
            // Rolldown CJS interop wrapper: `__toESM(x, ...)` or `runtime.__toESM(x, ...)`.
            let is_to_esm = match unwrap_expr(&call.callee) {
                Expression::Identifier(id) => id.name == "__toESM",
                callee => matches!(member_access(callee), Some((_, "__toESM"))),
            };
            is_to_esm
                && call
                    .arguments
                    .first()
                    .and_then(|arg| arg.as_expression())
                    .is_some_and(|arg| self.is_nsh_expr(arg))
        }

        fn is_nsh_expr(&self, expr: &Expression<'_>) -> bool {
            match unwrap_expr(expr) {
                Expression::Identifier(id) => {
                    self.resolved(id).is_some_and(|s| self.nsh_ns.contains(&s))
                }
                Expression::CallExpression(call) => self.is_nsh_call(call),
                Expression::ChainExpression(chain) => {
                    matches!(&chain.expression, ChainElement::CallExpression(call) if self.is_nsh_call(call))
                }
                Expression::AwaitExpression(await_expr) => {
                    matches!(
                        unwrap_expr(&await_expr.argument),
                        Expression::ImportExpression(imp) if spelled_str(&imp.source) == Some("nsh")
                    )
                }
                _ => false,
            }
        }

        fn is_host_expr(&self, expr: &Expression<'_>) -> bool {
            if let Expression::Identifier(id) = unwrap_expr(expr)
                && self
                    .resolved(id)
                    .is_some_and(|s| self.host_syms.contains(&s))
            {
                return true;
            }
            matches!(member_access(expr), Some((obj, "host")) if self.is_nsh_expr(obj))
        }

        fn is_host_method_expr(&self, expr: &Expression<'_>) -> bool {
            if let Expression::Identifier(id) = unwrap_expr(expr)
                && self
                    .resolved(id)
                    .is_some_and(|s| self.host_method_syms.contains(&s))
            {
                return true;
            }
            matches!(member_access(expr), Some((obj, "call" | "post")) if self.is_host_expr(obj))
        }

        fn bind_pattern(&mut self, pattern: &BindingPattern<'_>, value: &Expression<'_>) {
            let pattern = unwrap_binding_pattern(pattern);
            if self.is_nsh_expr(value) {
                match pattern {
                    BindingPattern::BindingIdentifier(id) => {
                        if let Some(sym) = id.symbol_id.get() {
                            self.nsh_ns.insert(sym);
                        }
                    }
                    BindingPattern::ObjectPattern(obj) => {
                        for prop in &obj.properties {
                            if property_key_name(&prop.key) == Some("host") {
                                self.bind_host_pattern(&prop.value);
                            }
                        }
                    }
                    _ => {}
                }
            } else if self.is_host_expr(value) {
                self.bind_host_pattern(pattern);
            } else if self.is_host_method_expr(value)
                && let BindingPattern::BindingIdentifier(id) = pattern
                && let Some(sym) = id.symbol_id.get()
            {
                self.host_method_syms.insert(sym);
            }
        }

        fn bind_host_pattern(&mut self, pattern: &BindingPattern<'_>) {
            match unwrap_binding_pattern(pattern) {
                BindingPattern::BindingIdentifier(id) => {
                    if let Some(sym) = id.symbol_id.get() {
                        self.host_syms.insert(sym);
                    }
                }
                BindingPattern::ObjectPattern(obj) => {
                    for prop in &obj.properties {
                        if matches!(property_key_name(&prop.key), Some("call" | "post"))
                            && let BindingPattern::BindingIdentifier(id) =
                                unwrap_binding_pattern(&prop.value)
                            && let Some(sym) = id.symbol_id.get()
                        {
                            self.host_method_syms.insert(sym);
                        }
                    }
                }
                _ => {}
            }
        }

        fn bind_assignment(&mut self, target: &AssignmentTarget<'_>, value: &Expression<'_>) {
            if self.is_nsh_expr(value) {
                match target {
                    AssignmentTarget::AssignmentTargetIdentifier(id) => {
                        if let Some(sym) = self.resolved(id) {
                            self.nsh_ns.insert(sym);
                        }
                    }
                    AssignmentTarget::ObjectAssignmentTarget(obj) => {
                        for prop in &obj.properties {
                            match prop {
                                AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p)
                                    if p.binding.name == "host" =>
                                {
                                    if let Some(sym) = self.resolved(&p.binding) {
                                        self.host_syms.insert(sym);
                                    }
                                }
                                AssignmentTargetProperty::AssignmentTargetPropertyProperty(p)
                                    if property_key_name(&p.name) == Some("host") =>
                                {
                                    self.bind_host_assignment_maybe_default(&p.binding);
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            } else if self.is_host_expr(value) {
                self.bind_host_assignment(target);
            } else if self.is_host_method_expr(value)
                && let AssignmentTarget::AssignmentTargetIdentifier(id) = target
                && let Some(sym) = self.resolved(id)
            {
                self.host_method_syms.insert(sym);
            }
        }

        fn bind_host_assignment(&mut self, target: &AssignmentTarget<'_>) {
            match target {
                AssignmentTarget::AssignmentTargetIdentifier(id) => {
                    if let Some(sym) = self.resolved(id) {
                        self.host_syms.insert(sym);
                    }
                }
                AssignmentTarget::ObjectAssignmentTarget(obj) => {
                    self.bind_host_object_assignment(obj);
                }
                _ => {}
            }
        }

        fn bind_host_assignment_maybe_default(
            &mut self,
            target: &AssignmentTargetMaybeDefault<'_>,
        ) {
            match target {
                AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                    self.bind_host_assignment(&d.binding);
                }
                AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(id) => {
                    if let Some(sym) = self.resolved(id) {
                        self.host_syms.insert(sym);
                    }
                }
                AssignmentTargetMaybeDefault::ObjectAssignmentTarget(obj) => {
                    self.bind_host_object_assignment(obj);
                }
                _ => {}
            }
        }

        fn bind_host_object_assignment(&mut self, obj: &ObjectAssignmentTarget<'_>) {
            for prop in &obj.properties {
                match prop {
                    AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p)
                        if matches!(p.binding.name.as_str(), "call" | "post") =>
                    {
                        if let Some(sym) = self.resolved(&p.binding) {
                            self.host_method_syms.insert(sym);
                        }
                    }
                    AssignmentTargetProperty::AssignmentTargetPropertyProperty(p)
                        if matches!(property_key_name(&p.name), Some("call" | "post")) =>
                    {
                        if let Some(id) = assignment_ident(&p.binding)
                            && let Some(sym) = self.resolved(id)
                        {
                            self.host_method_syms.insert(sym);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    struct BindingPass<'b, 's>(&'b mut Detector<'s>);

    impl<'a> Visit<'a> for BindingPass<'_, '_> {
        fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
            if let Some(init) = &it.init {
                self.0.bind_pattern(&it.id, init);
            }
            walk::walk_variable_declarator(self, it);
        }

        fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
            if it.operator == AssignmentOperator::Assign {
                self.0.bind_assignment(&it.left, &it.right);
            }
            walk::walk_assignment_expression(self, it);
        }
    }

    struct CallPass<'b, 's>(&'b mut Detector<'s>);

    impl<'a> Visit<'a> for CallPass<'_, '_> {
        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if self.0.found {
                return;
            }
            if self.0.is_host_method_expr(&it.callee) {
                self.0.found = true;
                return;
            }
            walk::walk_call_expression(self, it);
        }
    }

    fn unwrap_expr<'a, 'b>(mut expr: &'b Expression<'a>) -> &'b Expression<'a> {
        loop {
            match expr {
                Expression::ParenthesizedExpression(p) => expr = &p.expression,
                Expression::SequenceExpression(s) => {
                    if let Some(last) = s.expressions.last() {
                        expr = last;
                    } else {
                        return expr;
                    }
                }
                _ => return expr,
            }
        }
    }

    fn unwrap_binding_pattern<'a, 'b>(
        mut pattern: &'b BindingPattern<'a>,
    ) -> &'b BindingPattern<'a> {
        while let BindingPattern::AssignmentPattern(p) = pattern {
            pattern = &p.left;
        }
        pattern
    }

    fn spelled_str<'a>(expr: &'a Expression<'a>) -> Option<&'a str> {
        match unwrap_expr(expr) {
            Expression::StringLiteral(s) => Some(s.value.as_str()),
            Expression::TemplateLiteral(t) if t.expressions.is_empty() && t.quasis.len() == 1 => {
                t.quasis[0].value.cooked.as_deref()
            }
            _ => None,
        }
    }

    fn assignment_ident<'a>(
        target: &'a AssignmentTargetMaybeDefault<'a>,
    ) -> Option<&'a IdentifierReference<'a>> {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(id) => Some(id),
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => match &d.binding {
                AssignmentTarget::AssignmentTargetIdentifier(id) => Some(id),
                _ => None,
            },
            _ => None,
        }
    }

    fn property_key_name<'a>(key: &'a PropertyKey<'a>) -> Option<&'a str> {
        match key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
            _ => key.as_expression().and_then(spelled_str),
        }
    }

    fn member_access<'a, 'b>(expr: &'b Expression<'a>) -> Option<(&'b Expression<'a>, &'b str)> {
        match unwrap_expr(expr) {
            Expression::StaticMemberExpression(m) => Some((&m.object, m.property.name.as_str())),
            Expression::ComputedMemberExpression(m) => {
                Some((&m.object, spelled_str(&m.expression)?))
            }
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::StaticMemberExpression(m) => {
                    Some((&m.object, m.property.name.as_str()))
                }
                ChainElement::ComputedMemberExpression(m) => {
                    Some((&m.object, spelled_str(&m.expression)?))
                }
                _ => None,
            },
            _ => None,
        }
    }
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
    if !code.contains("__toESM(") {
        return code.to_owned();
    }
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

/// Start at modules with top-level `await` and follow static imports
/// backwards. A cycle enters the work list at most once per module.
/// The runtime still needs each waiting module's direct imports in order,
/// including synchronous ones.
fn set_waits(modules: &mut [HotModule], imports: Vec<Vec<String>>) {
    let mut pending: Vec<_> = modules
        .iter()
        .enumerate()
        .filter_map(|(i, m)| m.awaits.then_some(i))
        .collect();
    if pending.is_empty() {
        return;
    }
    let mut waiting: Vec<_> = modules.iter().map(|m| m.awaits).collect();
    let mut importers = std::collections::HashMap::<&str, Vec<usize>>::new();
    for (i, deps) in imports.iter().enumerate() {
        for dep in deps {
            importers.entry(dep).or_default().push(i);
        }
    }
    while let Some(i) = pending.pop() {
        if let Some(parents) = importers.remove(modules[i].id.as_str()) {
            for parent in parents {
                if !waiting[parent] {
                    waiting[parent] = true;
                    pending.push(parent);
                }
            }
        }
    }
    for ((module, deps), waits) in modules.iter_mut().zip(imports).zip(waiting) {
        module.waits = waits.then_some(deps);
    }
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
    bundle_hot_internal(entry, app_dir, ui_sets, context, false).await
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
    bundle_hot_internal(
        &options.entry,
        options.app_dir.as_deref(),
        &options.ui_sets,
        options.context.as_ref(),
        options.allow_design_modules,
    )
    .await
}

async fn bundle_hot_internal(
    entry: &std::path::Path,
    app_dir: Option<&std::path::Path>,
    ui_sets: &[nsh_core::element::description::SetDescription],
    context: Option<&nsh_core::element::BuildContext>,
    allow_design_modules: bool,
) -> Result<HotBundle, BundleError> {
    let start = Instant::now();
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
    let base_modules = Arc::new(compile::NativeModules::new(ui_sets));
    let resolve = ResolveSetup::read(&app)?.with_nshm_modules(&app, &base_modules)?;
    let modules = if resolve.hybrids.is_empty() {
        base_modules
    } else {
        Arc::new(base_modules.with_hybrids(resolve.hybrids.keys().cloned()))
    };
    let hybrids = Arc::new(resolve.hybrids.clone());
    let tailwind = tailwind_setup(&app, true, &AppInfo::default(), ui_sets)?;
    let capabilities = capabilities(&app)?;
    let links = app_links(&app)?;
    let build = BuildSetup::read(&app)?;
    let nshm_assets = crate::nshm::assets(&app).map_err(BundleError::other)?;
    let set_assets = Arc::new(
        plugin::set_assets::SetAssets::new_with_nshm(ui_sets, &nshm_assets, context)
            .map_err(BundleError::other)?,
    );
    let entry_import = bundler_path(&entry);
    let bundler_cwd = bundler_path(&cwd);
    let mut bundler = make_hot_bundler(HotBundlerSetup {
        entry,
        cwd,
        app: app.clone(),
        has_app_dir: app_dir.is_some(),
        entry_import,
        bundler_cwd,
        bundler_asset_root: bundler_path(&app),
        tailwind,
        resolve: &resolve,
        context,
        modules,
        hybrids,
        plugin_error: plugin_error.clone(),
        assets: assets.clone(),
        natives: natives.clone(),
        preloads: preloads.clone(),
        globs: globs.clone(),
        set_assets,
        allow_design_modules,
        strict_design_isolation: build.strict_design_isolation,
        incremental: None,
    })?;
    let output = bundler.generate().await.map_err(|e| {
        match plugin_error.lock().expect("error lock").take() {
            Some(message) => BundleError::other(message),
            None => BundleError::new(e.into_vec()),
        }
    })?;
    let raw_assets = std::mem::take(&mut *assets.lock().expect("assets lock"));
    let raw_globs = std::mem::take(&mut *globs.lock().expect("globs lock"));
    let natives = std::mem::take(&mut *natives.lock().expect("natives lock"));
    let preloads = std::mem::take(&mut *preloads.lock().expect("preloads lock"));
    assemble_hot_bundle(
        output,
        &bundler,
        HotAssembly {
            app: &app,
            natives,
            preloads,
            raw_assets,
            raw_globs,
            capabilities,
            links,
            start,
        },
    )
}

struct HotIncrementalSetup {
    transform_cache: Arc<Mutex<plugin::TransformCache>>,
    theme_gen: u64,
    deps: Arc<Mutex<plugin::IncrementalDeps>>,
}

struct HotBundlerSetup<'a> {
    entry: PathBuf,
    cwd: PathBuf,
    app: PathBuf,
    has_app_dir: bool,
    entry_import: PathBuf,
    bundler_cwd: PathBuf,
    bundler_asset_root: PathBuf,
    tailwind: Arc<plugin::ThemeSetup>,
    resolve: &'a ResolveSetup,
    context: Option<&'a nsh_core::element::BuildContext>,
    modules: Arc<compile::NativeModules>,
    hybrids: Arc<std::collections::BTreeMap<String, plugin::HybridModule>>,
    plugin_error: Arc<Mutex<Option<String>>>,
    assets: Arc<Mutex<Vec<PathBuf>>>,
    natives: Arc<Mutex<std::collections::BTreeSet<String>>>,
    preloads: Arc<Mutex<std::collections::BTreeSet<String>>>,
    globs: Arc<Mutex<Vec<crate::GlobDir>>>,
    set_assets: Arc<plugin::set_assets::SetAssets>,
    allow_design_modules: bool,
    strict_design_isolation: bool,
    incremental: Option<HotIncrementalSetup>,
}

fn make_hot_bundler(setup: HotBundlerSetup<'_>) -> Result<Bundler, BundleError> {
    let (experimental, transform_cache, theme_gen, incremental_deps) = match setup.incremental {
        Some(inc) => (
            Some(ExperimentalOptions {
                incremental_build: Some(true),
                ..Default::default()
            }),
            Some(inc.transform_cache),
            inc.theme_gen,
            Some(inc.deps),
        ),
        None => (None, None, 0, None),
    };
    let mut bundler_options = BundlerOptions {
        input: Some(vec![InputItem {
            import: setup.entry_import.to_string_lossy().into_owned(),
            ..Default::default()
        }]),
        cwd: Some(setup.bundler_cwd),
        dir: Some(".".into()),
        // One CommonJS chunk per module: modules can be replaced one by
        // one, and imports are read at use (`dep.name`), so a module run
        // again in place is seen by its importers.
        format: Some(OutputFormat::Cjs),
        preserve_modules: Some(true),
        // An entry kept outside its app: the app's modules are named from
        // its directory, as its own entry names them, not from the folder
        // both share.
        preserve_modules_root: setup
            .has_app_dir
            .then(|| setup.app.to_string_lossy().into_owned()),
        // Every statement stays. Rolldown still leaves out the exports
        // no module imports: an edit that starts using one changes the
        // exporting module too, which then runs again.
        treeshake: rolldown_common::TreeshakeOptions::Boolean(false),
        sourcemap: Some(SourceMapType::Hidden),
        // A module outside the modules' common directory gets a `../` name
        // (an app on D: importing an nshm on C: and `../../shared`, #7101,
        // or a cross-drive external entry in `%LOCALAPPDATA%` on `C:`),
        // which Rolldown rejects as leaving the output directory.
        sanitize_filename: Some(SanitizeFilename::Fn(Arc::new(|name| {
            let name = hot_chunk_name(name);
            Box::pin(async move { Ok(name) })
        }))),
        experimental,
        ..Default::default()
    };
    setup.resolve.apply(&mut bundler_options, false);
    if let Some(context) = setup.context {
        let defines = context.define_constants();
        if !defines.is_empty() {
            bundler_options
                .define
                .get_or_insert_with(Default::default)
                .extend(defines);
        }
    }
    Bundler::with_plugins(
        bundler_options,
        vec![Pluginable::new_shared(plugin::NshPlugin {
            root: setup.cwd,
            bundler_asset_root: setup.bundler_asset_root,
            asset_root: setup.app,
            error: setup.plugin_error,
            assets: setup.assets,
            hot: true,
            coverage: None,
            tailwind: setup.tailwind,
            entry: setup.entry,
            entry_import: setup.entry_import,
            natives: setup.natives,
            preloads: Some(setup.preloads),
            left_out: Arc::new(setup.resolve.left_out(&setup.modules)),
            aliased: Arc::new(
                setup
                    .resolve
                    .alias
                    .iter()
                    .map(|(from, _)| from.clone())
                    .collect(),
            ),
            modules: setup.modules,
            hybrids: setup.hybrids,
            split: false,
            names: Default::default(),
            globs: setup.globs,
            set_assets: setup.set_assets,
            allow_design_modules: setup.allow_design_modules,
            strict_design_isolation: setup.strict_design_isolation,
            asset_prefix: String::new(),
            transform_cache,
            theme_gen,
            incremental_deps,
        })],
    )
    .map_err(|e| BundleError::new(e.into_vec()))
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

/// A hot chunk name that stays inside the output directory: Rolldown's
/// default sanitizing (every character a file name cannot carry becomes
/// `_`), plus:
/// - `\` normalized to `/`
/// - `.` and empty segments stripped
/// - each `..` path segment replaced with `__`
/// - a leading `/` (a module on a UNC share or another root) prefixed with
///   `_abs_` so `/abs/x` cannot collide with `abs/x`
/// - a leading `..hidden` segment escaped as `_..hidden`
/// - an empty result falling back to `_`
fn hot_chunk_name(name: &str) -> String {
    let mut cleaned = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '\\' => cleaned.push('/'),
            '\0'..='\x1f'
            | '"'
            | '#'
            | '$'
            | '%'
            | '&'
            | '*'
            | '+'
            | ','
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '['
            | ']'
            | '^'
            | '`'
            | '{'
            | '|'
            | '}'
            | '\x7f' => cleaned.push('_'),
            c => cleaned.push(c),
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
            parts.push("__".to_owned());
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

#[cfg(test)]
fn sanitize_hot_chunk_name(name: &str) -> String {
    hot_chunk_name(name)
}

fn extract_live_module_ids(output: &rolldown::BundleOutput) -> Vec<String> {
    output
        .assets
        .iter()
        .filter_map(|a| match a {
            Output::Chunk(c) => Some(c.module_ids.iter().map(|m| m.as_str().to_owned())),
            _ => None,
        })
        .flatten()
        .collect()
}

/// Returns whether `output` references any external import not backed by a
/// local chunk, a linked native module, or (for dynamic imports) an optional
/// target-excluded native module. Rolldown's `ScanMode::Partial` incremental
/// pass can leave unresolved bare specifiers as externals without emitting an
/// `UnresolvedImport` warning, so checking the generated chunk imports catches
/// them before mutating incremental state.
fn has_unresolved_external_imports(
    output: &rolldown::BundleOutput,
    modules: &compile::NativeModules,
    left_out: &std::collections::HashSet<String>,
) -> bool {
    let chunk_files: std::collections::HashSet<&str> = output
        .assets
        .iter()
        .filter_map(|a| match a {
            Output::Chunk(c) => Some(c.filename.as_str()),
            _ => None,
        })
        .collect();
    output.assets.iter().any(|asset| {
        let Output::Chunk(chunk) = asset else {
            return false;
        };
        chunk.imports.iter().any(|spec| {
            let spec = spec.as_str();
            !chunk_files.contains(spec) && !modules.contains(spec)
        }) || chunk.dynamic_imports.iter().any(|spec| {
            let spec = spec.as_str();
            !chunk_files.contains(spec) && !modules.contains(spec) && !left_out.contains(spec)
        })
    })
}

/// Persistent hot-reload bundler that reuses its Tokio runtime, native module
/// table, per-file JSX/Tailwind transform cache, and Rolldown incremental
/// module graph across edits, so editing 1 file only re-parses and
/// re-transforms that file instead of the entire project.
pub struct HotBundler {
    runtime: tokio::runtime::Runtime,
    entry: PathBuf,
    cwd: PathBuf,
    app: PathBuf,
    has_app_dir: bool,
    entry_import: PathBuf,
    bundler_cwd: PathBuf,
    bundler_asset_root: PathBuf,
    ui_sets: Vec<nsh_core::element::description::SetDescription>,
    context: Option<nsh_core::element::BuildContext>,
    allow_design_modules: bool,
    modules: Arc<compile::NativeModules>,
    transform_cache: Arc<Mutex<plugin::TransformCache>>,
    theme_gen: u64,
    state: Option<HotBundlerState>,
}

struct HotBundlerState {
    bundler: Bundler,
    plugin_error: Arc<Mutex<Option<String>>>,
    deps: Arc<Mutex<plugin::IncrementalDeps>>,
    left_out: std::collections::HashSet<String>,
    capabilities: Option<nsh_core::access::Capabilities>,
    links: nsh_core::url_scheme::AppLinks,
    config_stamps: Vec<(PathBuf, Option<FileStamp>)>,
    /// Canonical source module path -> (Rolldown watch_files id, stamp).
    /// Excludes static asset files tracked in [`Self::asset_stamps`].
    module_stamps: std::collections::HashMap<PathBuf, (String, FileStamp)>,
    /// Shipped asset path -> canonical path and lightweight stamp.
    asset_stamps: std::collections::HashMap<PathBuf, AssetEntry>,
    has_missing_stubs: bool,
    last_bundle: Option<HotBundle>,
    last_build: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    hash: u64,
}

/// Maximum bytes read from each end of a static asset when sampling its content
/// for same-length, same-mtime edits. Keeps unhinted asset checks $O(1)$ per
/// file regardless of asset size while hashing small assets (`<= 8 KiB`) in full.
const ASSET_SAMPLE_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
struct AssetStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    sample_hash: u64,
}

#[derive(Debug, Clone)]
struct AssetEntry {
    canon: PathBuf,
    stamp: Option<AssetStamp>,
}

fn fast_bytes_hash(bytes: &[u8]) -> u64 {
    // FNV-1a 64-bit: fast, deterministic, zero extra dependencies.
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn fnv1a_update(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x100000001b3);
    }
}

fn asset_sample_hash(path: &std::path::Path, len: u64) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).ok()?;
    let mut h: u64 = 0xcbf29ce484222325;
    let mut buf = [0u8; ASSET_SAMPLE_BYTES];
    if len <= (ASSET_SAMPLE_BYTES as u64) * 2 {
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            fnv1a_update(&mut h, &buf[..n]);
        }
    } else {
        let mut remaining = ASSET_SAMPLE_BYTES;
        while remaining > 0 {
            let n = file.read(&mut buf[..remaining]).ok()?;
            if n == 0 {
                break;
            }
            fnv1a_update(&mut h, &buf[..n]);
            remaining -= n;
        }
        file.seek(SeekFrom::End(-(ASSET_SAMPLE_BYTES as i64)))
            .ok()?;
        let mut remaining = ASSET_SAMPLE_BYTES;
        while remaining > 0 {
            let n = file.read(&mut buf[..remaining]).ok()?;
            if n == 0 {
                break;
            }
            fnv1a_update(&mut h, &buf[..n]);
            remaining -= n;
        }
    }
    Some(h)
}

fn asset_stamp(path: &std::path::Path) -> Option<AssetStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    let sample_hash = asset_sample_hash(path, len)?;
    Some(AssetStamp {
        modified: meta.modified().ok(),
        len,
        sample_hash,
    })
}

fn asset_stamp_changed(
    path: &std::path::Path,
    prev: Option<&AssetStamp>,
    check_hash: bool,
) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return prev.is_some();
    };
    if !meta.is_file() {
        return prev.is_some();
    }
    let Some(prev) = prev else {
        return true;
    };
    if meta.len() != prev.len || meta.modified().ok() != prev.modified {
        return true;
    }
    if check_hash {
        return asset_sample_hash(path, meta.len()) != Some(prev.sample_hash);
    }
    false
}

fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
        hash: fast_bytes_hash(&bytes),
    })
}

fn file_stamp_changed(path: &std::path::Path, prev: &FileStamp, check_hash: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return true;
    };
    if !meta.is_file() {
        return true;
    }
    if meta.len() != prev.len || meta.modified().ok() != prev.modified {
        return true;
    }
    if check_hash {
        let Ok(bytes) = std::fs::read(path) else {
            return true;
        };
        return fast_bytes_hash(&bytes) != prev.hash;
    }
    false
}

fn collect_config_stamps(
    app: &std::path::Path,
    cwd: &std::path::Path,
) -> Vec<(PathBuf, Option<FileStamp>)> {
    let mut paths = vec![
        app.join("nsh.json"),
        app.join(crate::nshm::LOCK),
        app.join("package.json"),
    ];
    if cwd != app {
        paths.push(cwd.join("package.json"));
    }
    if let Ok(Some(config)) = crate::app_dir::read_optional(&app.join("nsh.json"))
        && let Ok(config) = serde_json::from_str::<serde_json::Value>(&config)
        && let Some(theme) = config.get("theme").and_then(|v| v.as_str())
    {
        paths.push(app.join(theme));
    }
    paths.extend(nsh_i18n::locale_files(app));
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .map(|p| {
            let stamp = file_stamp(&p);
            (p, stamp)
        })
        .collect()
}

struct HotAssembly<'a> {
    app: &'a std::path::Path,
    natives: std::collections::BTreeSet<String>,
    preloads: std::collections::BTreeSet<String>,
    raw_assets: Vec<PathBuf>,
    raw_globs: Vec<crate::GlobDir>,
    capabilities: Option<nsh_core::access::Capabilities>,
    links: nsh_core::url_scheme::AppLinks,
    start: Instant,
}

fn assemble_hot_bundle(
    output: rolldown::BundleOutput,
    bundler: &Bundler,
    meta: HotAssembly<'_>,
) -> Result<HotBundle, BundleError> {
    let HotAssembly {
        app,
        natives,
        preloads,
        raw_assets,
        raw_globs,
        capabilities,
        links,
        start,
    } = meta;
    BundleError::unresolved(output.warnings, false)?;
    let mut modules = Vec::new();
    let mut imports = Vec::new();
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
        if chunk.is_entry {
            entry_id = Some(id.clone());
        }
        let (code, awaits) = restore_awaits(&id, &chunk.code)?;
        let code = native_default_interop(&code, |spec| natives.contains(spec));
        let deps = chunk.imports.iter().map(|i| i.to_string());
        imports.push(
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
    set_waits(&mut modules, imports);
    let mut assets: Vec<PathBuf> = raw_assets
        .into_iter()
        .filter_map(|p| p.strip_prefix(app).ok().map(PathBuf::from))
        .collect();
    assets.sort();
    assets.dedup();
    if let Some(warning) = ungranted_host(
        modules.iter().map(|m| m.code.as_str()),
        capabilities.as_ref(),
    ) {
        log::warn!(target: "nsh::build", "{warning}");
    }
    let (glob_dirs, glob_patterns) = searched_globs_from(raw_globs, app);
    let watch_files = watch_files(bundler, app, app, &assets);
    Ok(HotBundle {
        modules,
        natives: natives.into_iter().collect(),
        preloads: preloads.into_iter().collect(),
        entry: entry_id.ok_or_else(|| BundleError::other("bundle produced no entry chunk"))?,
        assets,
        watch_files,
        asset_root: app.to_path_buf(),
        glob_dirs,
        glob_patterns,
        capabilities,
        links,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

impl HotBundler {
    /// Creates a persistent hot bundler for `entry`.
    pub fn new(
        entry: &std::path::Path,
        ui_sets: &[nsh_core::element::description::SetDescription],
    ) -> Result<Self, BundleError> {
        Self::with_options(&HotOptions {
            entry: entry.to_path_buf(),
            ui_sets: ui_sets.to_vec(),
            ..Default::default()
        })
    }

    /// Creates a persistent hot bundler with explicit [`HotOptions`]
    /// (`app_dir`, `context`, `allow_design_modules`, `ui_sets`).
    pub fn with_options(options: &HotOptions) -> Result<Self, BundleError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(BundleError::other)?;
        let entry = dunce::canonicalize(&options.entry).map_err(|e| {
            BundleError::other(format!("entry not found: {}: {e}", options.entry.display()))
        })?;
        let entry_dir = entry
            .parent()
            .ok_or_else(|| BundleError::other("entry has no parent directory"))?
            .to_path_buf();
        let app = app_dir_of(options.app_dir.as_deref(), &entry_dir)?;
        let has_app_dir = options.app_dir.is_some();
        let cwd = if has_app_dir { app.clone() } else { entry_dir };
        let entry_import = bundler_path(&entry);
        let bundler_cwd = bundler_path(&cwd);
        let bundler_asset_root = bundler_path(&app);
        let modules = Arc::new(compile::NativeModules::new(&options.ui_sets));
        Ok(Self {
            runtime,
            entry,
            cwd,
            app,
            has_app_dir,
            entry_import,
            bundler_cwd,
            bundler_asset_root,
            ui_sets: options.ui_sets.clone(),
            context: options.context.clone(),
            allow_design_modules: options.allow_design_modules,
            modules,
            transform_cache: Arc::new(Mutex::new(plugin::TransformCache::default())),
            theme_gen: 0,
            state: None,
        })
    }

    /// Rebuilds the development bundle, automatically detecting modified files.
    pub fn rebuild(&mut self) -> Result<HotBundle, BundleError> {
        self.rebuild_inner(None)
    }

    /// Rebuilds the development bundle given file paths reported by a watcher.
    pub fn rebuild_changed(&mut self, changed_paths: &[PathBuf]) -> Result<HotBundle, BundleError> {
        self.rebuild_inner(Some(changed_paths))
    }

    fn rebuild_inner(&mut self, hinted: Option<&[PathBuf]>) -> Result<HotBundle, BundleError> {
        let start = Instant::now();
        let current_config = collect_config_stamps(&self.app, &self.cwd);
        let hinted_raw: std::collections::HashSet<&std::path::Path> =
            hinted.into_iter().flatten().map(PathBuf::as_path).collect();
        let hinted_canon: std::collections::HashSet<PathBuf> = hinted
            .into_iter()
            .flatten()
            .map(|p| dunce::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();

        // Decide whether we can run an incremental partial scan on the cached Bundler.
        let plan = if let Some(state) = &self.state {
            let config_unchanged = state.config_stamps == current_config;
            let check_hash =
                hinted.is_none() && state.last_build.elapsed() < std::time::Duration::from_secs(2);
            let assets_unchanged = config_unchanged
                && state.asset_stamps.iter().all(|(p, entry)| {
                    !hinted_raw.contains(p.as_path())
                        && !hinted_canon.contains(&entry.canon)
                        && !asset_stamp_changed(p, entry.stamp.as_ref(), check_hash)
                });
            if !config_unchanged || !assets_unchanged {
                None
            } else {
                let has_new_hinted = hinted.is_none()
                    || hinted_canon
                        .iter()
                        .any(|p| !state.module_stamps.contains_key(p));
                if state.has_missing_stubs && has_new_hinted {
                    // A previously unresolved import may now exist on disk.
                    None
                } else {
                    let mut changed_ids = Vec::new();
                    let mut changed_paths = Vec::new();
                    let mut deleted = false;
                    for (path, (id, stamp)) in &state.module_stamps {
                        if !path.is_file() {
                            deleted = true;
                            break;
                        }
                        let is_hinted = hinted_canon.contains(path);
                        if is_hinted || file_stamp_changed(path, stamp, check_hash) {
                            changed_ids.push(id.clone());
                            changed_paths.push(path.clone());
                        }
                    }
                    if deleted {
                        None
                    } else {
                        // Modules expanding `import.meta.glob` must re-scan when a new
                        // file appears on disk (or when rebuilding without path hints).
                        if has_new_hinted {
                            let glob_ids = state.deps.lock().expect("deps lock").glob_module_ids();
                            for id in glob_ids {
                                if !changed_ids.contains(&id) {
                                    changed_ids.push(id);
                                }
                            }
                        }
                        Some((changed_ids, changed_paths))
                    }
                }
            }
        } else {
            None
        };

        if let Some((changed_ids, changed_paths)) = plan {
            let state = self.state.as_mut().expect("state checked");
            if changed_ids.is_empty()
                && let Some(prev) = &state.last_bundle
            {
                let mut bundle = prev.clone();
                bundle.elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                return Ok(bundle);
            }
            *state.plugin_error.lock().expect("error lock") = None;
            state
                .deps
                .lock()
                .expect("deps lock")
                .invalidate_modules(changed_ids.iter().map(String::as_str));
            let scan_ids = changed_ids.iter().map(|s| s.as_str().into()).collect();
            let output = self
                .runtime
                .block_on(
                    state
                        .bundler
                        .incremental_generate(ScanMode::Partial(scan_ids)),
                )
                .map_err(
                    |e| match state.plugin_error.lock().expect("error lock").take() {
                        Some(message) => BundleError::other(message),
                        None => BundleError::new(e.into_vec()),
                    },
                );
            let output = match output {
                Ok(output) => output,
                Err(err) => {
                    // Mark changed paths dirty so fixing the error triggers a rebuild.
                    for p in &changed_paths {
                        if let Some((_, stamp)) = state.module_stamps.get_mut(p) {
                            stamp.len = u64::MAX;
                        }
                    }
                    return Err(err);
                }
            };
            let has_unresolved = output
                .warnings
                .iter()
                .any(|w| matches!(w.kind(), rolldown_error::EventKind::UnresolvedImport))
                || has_unresolved_external_imports(&output, &self.modules, &state.left_out);
            if has_unresolved {
                // Drop the incremental graph and fall through to a clean full
                // rebuild so `UnresolvedImport` is reported accurately and
                // untouched modules' deps/assets are never pruned on failure.
                self.state = None;
            } else {
                let live_ids = extract_live_module_ids(&output);
                let live_set: std::collections::HashSet<&str> =
                    live_ids.iter().map(String::as_str).collect();
                let (natives, preloads, raw_assets, raw_globs) = state
                    .deps
                    .lock()
                    .expect("deps lock")
                    .prune_and_collect(&live_set);
                let mut bundle = match assemble_hot_bundle(
                    output,
                    &state.bundler,
                    HotAssembly {
                        app: &self.app,
                        natives,
                        preloads,
                        raw_assets: raw_assets.clone(),
                        raw_globs,
                        capabilities: state.capabilities.clone(),
                        links: state.links.clone(),
                        start,
                    },
                ) {
                    Ok(bundle) => bundle,
                    Err(err) => {
                        self.state = None;
                        return Err(err);
                    }
                };
                self.transform_cache
                    .lock()
                    .expect("transform cache lock")
                    .retain_live(&live_set);
                // Reuse stamps for unchanged assets; only sample newly added ones.
                let mut next_assets = std::collections::HashMap::with_capacity(raw_assets.len());
                for path in raw_assets {
                    if next_assets.contains_key(&path) {
                        continue;
                    }
                    if let Some(prev) = state.asset_stamps.get(&path) {
                        next_assets.insert(path, prev.clone());
                    } else {
                        let canon = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
                        let stamp = asset_stamp(&path);
                        next_assets.insert(path, AssetEntry { canon, stamp });
                    }
                }
                let asset_canons: std::collections::HashSet<&std::path::Path> =
                    next_assets.values().map(|e| e.canon.as_path()).collect();
                let changed_set: std::collections::HashSet<&std::path::Path> =
                    changed_paths.iter().map(PathBuf::as_path).collect();
                // Refresh stamps for currently live source modules, reusing
                // canonical paths and stamps for unchanged modules and skipping
                // static assets tracked in `next_assets`.
                let id_to_canon: std::collections::HashMap<&str, PathBuf> = state
                    .module_stamps
                    .iter()
                    .map(|(canon, (id, _))| (id.as_str(), canon.clone()))
                    .collect();
                let mut next_modules = std::collections::HashMap::with_capacity(live_ids.len());
                for id in &live_ids {
                    if id.starts_with('\0') {
                        continue;
                    }
                    let canon = if let Some(c) = id_to_canon.get(id.as_str()) {
                        c.clone()
                    } else {
                        let path = PathBuf::from(id);
                        if !path.is_file() {
                            continue;
                        }
                        dunce::canonicalize(&path).unwrap_or(path)
                    };
                    if asset_canons.contains(canon.as_path()) {
                        continue;
                    }
                    let stamp = if !changed_set.contains(canon.as_path())
                        && let Some((_, old)) = state.module_stamps.get(&canon)
                    {
                        old.clone()
                    } else if let Some(s) = file_stamp(&canon) {
                        s
                    } else {
                        continue;
                    };
                    next_modules.insert(canon, (id.clone(), stamp));
                }
                state.module_stamps = next_modules;
                state.asset_stamps = next_assets;
                state.has_missing_stubs = live_ids
                    .iter()
                    .any(|id| id.starts_with(crate::resilient::MISSING_MODULE_ID_PREFIX));
                // Rolldown's `watch_files()` only lists the modules scanned by
                // this partial pass. The dev watcher filters edits against
                // `watch_files`, so keep every live module and asset from the
                // refreshed graph; otherwise edits to untouched modules are
                // ignored until a full rebuild.
                bundle
                    .watch_files
                    .extend(state.module_stamps.keys().cloned());
                bundle
                    .watch_files
                    .extend(state.asset_stamps.values().map(|entry| entry.canon.clone()));
                bundle.watch_files.sort();
                bundle.watch_files.dedup();
                state.last_bundle = Some(bundle.clone());
                state.last_build = Instant::now();
                return Ok(bundle);
            }
        }

        // Full rebuild (initial build, config/asset change, or deleted file).
        let config_changed = self
            .state
            .as_ref()
            .is_some_and(|s| s.config_stamps != current_config);
        if config_changed {
            self.theme_gen += 1;
            self.transform_cache
                .lock()
                .expect("transform cache lock")
                .clear();
        }
        let tailwind = tailwind_setup(&self.app, true, &AppInfo::default(), &self.ui_sets)?;
        let capabilities = capabilities(&self.app)?;
        let links = app_links(&self.app)?;
        let resolve = ResolveSetup::read(&self.app)?.with_nshm_modules(&self.app, &self.modules)?;
        let effective_modules = if resolve.hybrids.is_empty() {
            self.modules.clone()
        } else {
            Arc::new(self.modules.with_hybrids(resolve.hybrids.keys().cloned()))
        };
        let hybrids = Arc::new(resolve.hybrids.clone());
        let build = BuildSetup::read(&self.app)?;
        let nshm_assets = crate::nshm::assets(&self.app).map_err(BundleError::other)?;
        let set_assets = Arc::new(
            plugin::set_assets::SetAssets::new_with_nshm(
                &self.ui_sets,
                &nshm_assets,
                self.context.as_ref(),
            )
            .map_err(BundleError::other)?,
        );
        let natives = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let preloads = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let plugin_error = Arc::new(Mutex::new(None));
        let assets = Arc::new(Mutex::new(Vec::new()));
        let globs = Arc::new(Mutex::new(Vec::new()));
        let deps = Arc::new(Mutex::new(plugin::IncrementalDeps::default()));
        let mut bundler = make_hot_bundler(HotBundlerSetup {
            entry: self.entry.clone(),
            cwd: self.cwd.clone(),
            app: self.app.clone(),
            has_app_dir: self.has_app_dir,
            entry_import: self.entry_import.clone(),
            bundler_cwd: self.bundler_cwd.clone(),
            bundler_asset_root: self.bundler_asset_root.clone(),
            tailwind,
            resolve: &resolve,
            context: self.context.as_ref(),
            modules: effective_modules,
            hybrids,
            plugin_error: plugin_error.clone(),
            assets,
            natives,
            preloads,
            globs,
            set_assets,
            allow_design_modules: self.allow_design_modules,
            strict_design_isolation: build.strict_design_isolation,
            incremental: Some(HotIncrementalSetup {
                transform_cache: self.transform_cache.clone(),
                theme_gen: self.theme_gen,
                deps: deps.clone(),
            }),
        })?;
        let output = self
            .runtime
            .block_on(bundler.incremental_generate(ScanMode::Full))
            .map_err(|e| match plugin_error.lock().expect("error lock").take() {
                Some(message) => BundleError::other(message),
                None => BundleError::new(e.into_vec()),
            })?;
        let live_ids = extract_live_module_ids(&output);
        let live_set: std::collections::HashSet<&str> =
            live_ids.iter().map(String::as_str).collect();
        let (natives, preloads, raw_assets, raw_globs) =
            deps.lock().expect("deps lock").prune_and_collect(&live_set);
        let bundle = assemble_hot_bundle(
            output,
            &bundler,
            HotAssembly {
                app: &self.app,
                natives,
                preloads,
                raw_assets: raw_assets.clone(),
                raw_globs,
                capabilities: capabilities.clone(),
                links: links.clone(),
                start,
            },
        )?;
        self.transform_cache
            .lock()
            .expect("transform cache lock")
            .retain_live(&live_set);
        let prev_state = self.state.as_ref();
        let check_hash = hinted.is_none()
            && prev_state
                .is_some_and(|s| s.last_build.elapsed() < std::time::Duration::from_secs(2));
        let mut asset_stamps = std::collections::HashMap::with_capacity(raw_assets.len());
        for path in raw_assets {
            if asset_stamps.contains_key(&path) {
                continue;
            }
            if let Some(prev) = prev_state.and_then(|s| s.asset_stamps.get(&path))
                && !hinted_raw.contains(path.as_path())
                && !hinted_canon.contains(&prev.canon)
                && !asset_stamp_changed(&path, prev.stamp.as_ref(), check_hash)
            {
                asset_stamps.insert(path, prev.clone());
            } else {
                let canon = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
                let stamp = asset_stamp(&path);
                asset_stamps.insert(path, AssetEntry { canon, stamp });
            }
        }
        let asset_canons: std::collections::HashSet<&std::path::Path> =
            asset_stamps.values().map(|e| e.canon.as_path()).collect();
        let mut module_stamps = std::collections::HashMap::with_capacity(live_ids.len());
        for id in &live_ids {
            if id.starts_with('\0') {
                continue;
            }
            let path = PathBuf::from(id);
            if !path.is_file() {
                continue;
            }
            let canon = dunce::canonicalize(&path).unwrap_or(path);
            if asset_canons.contains(canon.as_path()) {
                continue;
            }
            if let Some(stamp) = file_stamp(&canon) {
                module_stamps.insert(canon, (id.clone(), stamp));
            }
        }
        let has_missing_stubs = live_ids
            .iter()
            .any(|id| id.starts_with(crate::resilient::MISSING_MODULE_ID_PREFIX));
        let left_out = resolve.left_out(&self.modules).into_keys().collect();
        self.state = Some(HotBundlerState {
            bundler,
            plugin_error,
            deps,
            left_out,
            capabilities,
            links,
            config_stamps: current_config,
            module_stamps,
            asset_stamps,
            has_missing_stubs,
            last_bundle: Some(bundle.clone()),
            last_build: Instant::now(),
        });
        Ok(bundle)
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
    fn hot_chunk_names_stay_in_the_output_directory() {
        assert_eq!(
            super::hot_chunk_name("../../packages/shared/helper"),
            "__/__/packages/shared/helper"
        );
        assert_eq!(super::hot_chunk_name("src/app"), "src/app");
        assert_eq!(super::hot_chunk_name("a/..b/c"), "a/..b/c");
        assert_eq!(super::hot_chunk_name("C:/x?y"), "C_/x_y");
        assert_eq!(
            super::hot_chunk_name("//server/share/x"),
            "_abs_/server/share/x"
        );
        assert_eq!(super::hot_chunk_name("/abs/x"), "_abs_/abs/x");
        assert_eq!(super::hot_chunk_name(r"a\b\c"), "a/b/c");
        assert_eq!(super::hot_chunk_name(""), "_");
    }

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

    #[test]
    fn host_call_detection_covers_minified_esm_namespaces_and_cjs() {
        for code in [
            // Minified ESM and single quotes.
            r#"import{host as h}from"nsh";h.call("save",1);"#,
            r#"import{View as t,host as h}from"nsh";h.post(`ready`);"#,
            "import { host } from 'nsh'; host.call('save', 1);",
            "import { host as h } from 'nsh'; h.post('ready');",
            r#"import { "host" as h } from "nsh"; h.call("save");"#,
            // ESM namespace imports and destructuring.
            r#"import * as n from "nsh"; n.host.call("save", 1);"#,
            r#"import*as r from"nsh";r.host.post(`ready`);"#,
            r#"import * as n from "nsh"; const { host } = n; host.post("ready");"#,
            r#"import * as n from "nsh"; const { host: h } = n; h.call("save");"#,
            r#"import * as n from "nsh"; const h = n.host; h.call("save");"#,
            // CJS require("nsh") variants (including Rolldown's __toESM wrapper).
            r#"const n = require("nsh"); n.host.call("save", 1);"#,
            "const n = require('nsh'); n.host.post('ready');",
            r#"const { host } = require("nsh"); host.post("x");"#,
            r#"const { host: h } = require("nsh"); h.call("x");"#,
            r#"require("nsh").host.call("save", 1);"#,
            r#"const h = require("nsh").host; h.post("ready");"#,
            r#"var n = __toESM(require("nsh")); n.host.call("save", 1);"#,
            r#"let nsh = require("nsh"); nsh = require_runtime.__toESM(nsh); nsh.host.call("save");"#,
            r#"let nsh = require("nsh"); nsh = require_runtime.__toESM(nsh)   ; const { host } = nsh; host.post("ready");"#,
            // Optional chaining, computed properties, extracted methods, and hoisting.
            r#"import { host } from "nsh"; host?.call("save");"#,
            r#"import { host } from "nsh"; host.post?.("ready");"#,
            r#"import * as n from "nsh"; n?.host?.["call"]?.("save");"#,
            r#"import { host } from "nsh"; (0, host.call)("save");"#,
            r#"import { host } from "nsh"; const { call } = host; call("save");"#,
            r#"function run() { return h.call("save"); } var h = require("nsh").host;"#,
            r#"let host; ({ host } = require("nsh")); host.call("save");"#,
            r#"let h; ({ host: h = fallback } = require("nsh")); h.post("ready");"#,
            r#"async function run() { const { host } = await import("nsh"); host.call("save"); }"#,
        ] {
            assert!(
                super::ungranted_host([code], None).is_some(),
                "expected warning for: {code}"
            );
        }

        for code in [
            // Non-calling uses of `host`.
            r#"import { host } from "nsh"; host.params.demo; host.on("open", f); host.off("open", f);"#,
            r#"import * as n from "nsh"; n.host.params.demo; n.host.on("open", f);"#,
            r#"const n = require("nsh"); n.host.params.demo; n.host.on("open", f);"#,
            r#"const { host } = require("nsh"); host.available();"#,
            // String literals and comments must not trigger.
            r#"const s = 'import { host } from "nsh"; host.call("save")';"#,
            r#"const t = `require("nsh").host.post("ready")`;"#,
            "// import { host } from \"nsh\"; host.call(\"save\");\n",
            "/* const { host } = require(\"nsh\"); host.post(\"x\"); */\n",
            // Unrelated modules, computed variable keys, or shadowed bindings must not trigger.
            r#"import { host } from "./host"; host.call("save");"#,
            r#"import { host } from "nsh/base"; host.call("save");"#,
            r#"const { host } = require("./nsh"); host.call("save");"#,
            r#"const host = "View"; const { [host]: v } = require("nsh"); v.call("save");"#,
            r#"const host = { call() {} }; host.call("save");"#,
            r#"import { host } from "nsh"; host.params; function f(host) { host.call("save"); }"#,
            r#"import { host } from "nsh"; host.on("x", () => { const host = local(); host.post("y"); });"#,
            r#"import * as n from "nsh"; n.View; function f(n) { n.host.call("save"); }"#,
            r#"const n = require("nsh"); n.View; { const n = other; n.host.post("x"); }"#,
            r#"function f(require) { require("nsh").host.call("save"); }"#,
        ] {
            assert!(
                super::ungranted_host([code], None).is_none(),
                "unexpected warning for: {code}"
            );
        }
    }

    #[test]
    fn ungranted_host_warns_for_real_minified_and_hot_bundles() {
        let cases = [
            (
                "named-call",
                "import { host, mount, View } from \"nsh\";\n\
                 mount(() => <View onPress={() => host.call(\"save\", 1)} />);\n",
                false,
                true,
            ),
            (
                "alias-post",
                "import { host as h, mount, View } from \"nsh\";\n\
                 mount(() => <View onPress={() => h.post(\"ready\")} />);\n",
                false,
                true,
            ),
            (
                "namespace-call",
                "import * as nsh from \"nsh\";\n\
                 nsh.mount(() => <nsh.View onPress={() => nsh.host.call(\"save\", 1)} />);\n",
                true,
                true,
            ),
            (
                "namespace-destructure-post",
                "import * as nsh from \"nsh\";\n\
                 const { host } = nsh;\n\
                 nsh.mount(() => <nsh.View onPress={() => host.post(\"ready\")} />);\n",
                false,
                true,
            ),
            (
                "read-only-host",
                "import { host, mount, View } from \"nsh\";\n\
                 mount(() => <View onPress={() => { host.params.demo; host.on(\"open\", () => {}); }} />);\n",
                false,
                false,
            ),
        ];

        for (name, src, esm_pkg, expect_warning) in cases {
            let dir = single(&format!("host-warn-{name}"), src);
            if esm_pkg {
                std::fs::write(dir.join("package.json"), r#"{"type":"module"}"#).unwrap();
            }

            let minified = bundle_app(&dir, false);
            let min_codes = std::iter::once(minified.code.as_str())
                .chain(minified.chunks.iter().map(|c| c.code.as_str()));
            assert_eq!(
                super::ungranted_host(min_codes, minified.capabilities.as_ref()).is_some(),
                expect_warning,
                "minified bundle mismatch for {name}: {}",
                minified.code
            );

            let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
            assert_eq!(
                super::ungranted_host(
                    hot.modules.iter().map(|m| m.code.as_str()),
                    hot.capabilities.as_ref(),
                )
                .is_some(),
                expect_warning,
                "hot bundle mismatch for {name}"
            );

            let mut hot_bundler = HotBundler::new(&dir.join("App.tsx"), &[]).unwrap();
            let incremental = hot_bundler.rebuild().unwrap();
            assert_eq!(
                super::ungranted_host(
                    incremental.modules.iter().map(|m| m.code.as_str()),
                    incremental.capabilities.as_ref(),
                )
                .is_some(),
                expect_warning,
                "HotBundler mismatch for {name}"
            );

            let _ = std::fs::remove_dir_all(dir);
        }

        // Split bundle: a lazy chunk calling `host.call` still warns when ungranted,
        // and stops warning once `nsh.json` declares `capabilities.host`.
        let dir = single(
            "host-warn-split",
            "import { mount, View } from \"nsh\";\n\
             mount(() => <View onPress={() => import(\"./lazy\")} />);\n",
        );
        std::fs::write(
            dir.join("lazy.ts"),
            "import { host } from \"nsh\";\nexport const run = () => host.call(\"save\", 1);\n",
        )
        .unwrap();
        let split = bundle_app(&dir, true);
        let split_codes = std::iter::once(split.code.as_str())
            .chain(split.chunks.iter().map(|c| c.code.as_str()));
        assert!(super::ungranted_host(split_codes, split.capabilities.as_ref()).is_some());

        std::fs::write(
            dir.join("nsh.json"),
            r#"{"capabilities":{"host":["save"]}}"#,
        )
        .unwrap();
        let granted = bundle_app(&dir, true);
        let granted_codes = std::iter::once(granted.code.as_str())
            .chain(granted.chunks.iter().map(|c| c.code.as_str()));
        assert!(super::ungranted_host(granted_codes, granted.capabilities.as_ref()).is_none());
        let granted_hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(
            super::ungranted_host(
                granted_hot.modules.iter().map(|m| m.code.as_str()),
                granted_hot.capabilities.as_ref(),
            )
            .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bundles_explicit_ts_and_tsx_relative_extensions() {
        let dir = single(
            "explicit-ts-ext",
            "import { mount } from \"nsh\";\n\
             import { greet } from \"./helper.ts\";\n\
             import { Badge } from \"./Badge.tsx\";\n\
             mount(() => <Badge label={greet(\"NSH\")} />);\n",
        );
        std::fs::write(
            dir.join("helper.ts"),
            "export function greet(name: string): string { return `Hello, ${name}`; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Badge.tsx"),
            "import { Text } from \"nsh\";\n\
             export function Badge(props: { label: string }) { return <Text>{props.label}</Text>; }\n",
        )
        .unwrap();

        let bundled = bundle_app(&dir, false);
        assert!(bundled.code.contains("Hello,"), "{}", bundled.code);
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        assert!(
            hot.modules.iter().any(|m| m.code.contains("Hello,")),
            "hot bundle should include helper.ts"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    use super::*;

    fn config_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nsh-config-read-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read_error<T>(result: Result<T, BundleError>) -> BundleError {
        match result {
            Err(error) => error,
            Ok(_) => panic!("an unreadable nsh.json read as absent"),
        }
    }

    #[test]
    fn an_unreadable_nsh_json_is_an_error_to_every_reader() {
        for directory in [false, true] {
            let dir = config_dir(if directory { "directory" } else { "utf8" });
            if directory {
                std::fs::create_dir(dir.join("nsh.json")).unwrap();
            } else {
                std::fs::write(dir.join("nsh.json"), b"{ \"name\": \"Caf\xe9\" }").unwrap();
            }
            for error in [
                read_error(capabilities(&dir)),
                read_error(url_schemes(&dir)),
                read_error(app_links(&dir)),
                read_error(main_window(&dir)),
                read_error(application(&dir)),
                read_error(class_theme(&dir)),
                read_error(tailwind_setup(&dir, false, &AppInfo::default(), &[])),
                read_error(ResolveSetup::read(&dir)),
                read_error(BuildSetup::read(&dir)),
            ] {
                assert!(error.plain.contains("nsh.json"), "{}", error.plain);
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        let dir = config_dir("absent");
        assert!(matches!(capabilities(&dir), Ok(None)));
        assert_eq!(url_schemes(&dir).unwrap(), Vec::<String>::new());
        assert!(app_links(&dir).is_ok());
        assert!(matches!(main_window(&dir), Ok(None)));
        assert!(matches!(application(&dir), Ok(None)));
        assert!(class_theme(&dir).is_ok());
        assert!(tailwind_setup(&dir, false, &AppInfo::default(), &[]).is_ok());
        assert!(BuildSetup::read(&dir).is_ok());
        let setup = ResolveSetup::read(&dir).unwrap();
        assert!(setup.conditions.is_none());
        assert!(setup.alias.is_empty());
        assert!(setup.nshm_modules.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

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

    fn hot_module(id: &str, awaits: bool) -> HotModule {
        HotModule {
            id: id.into(),
            code: String::new(),
            map: None,
            embedded: false,
            awaits,
            waits: None,
        }
    }

    #[test]
    fn hot_waits_reach_importers_through_cycles_and_preserve_direct_import_order() {
        let mut modules =
            ["app", "a", "b", "plain", "async", "x", "y"].map(|id| hot_module(id, id == "async"));
        let imports = vec![
            vec!["b".into(), "plain".into(), "a".into()],
            vec!["b".into(), "async".into()],
            vec!["a".into()],
            vec![],
            vec!["plain".into()],
            vec!["y".into()],
            vec!["x".into()],
        ];
        set_waits(&mut modules, imports.clone());
        for (i, m) in modules.iter().enumerate() {
            let waits = matches!(m.id.as_str(), "app" | "a" | "b" | "async");
            assert_eq!(m.waits.as_ref(), waits.then_some(&imports[i]), "{}", m.id);
        }
    }

    #[test]
    #[ignore]
    fn bench_hot_await_chain() {
        let count = 2_000;
        let mut modules: Vec<_> = (0..count)
            .map(|i| hot_module(&format!("{i}.js"), i + 1 == count))
            .collect();
        let imports = (0..count)
            .map(|i| {
                if i + 1 < count {
                    vec![format!("{}.js", i + 1)]
                } else {
                    Vec::new()
                }
            })
            .collect();
        let start = Instant::now();
        set_waits(&mut modules, imports);
        eprintln!("await {count}: {:?}", start.elapsed());
        assert!(modules.iter().all(|m| m.waits.is_some()));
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

    /// An import cycle through a module that awaits: both members wait for
    /// each other in the bundle, in their import order, and the hot runtime
    /// (`nsh-js` `hot.rs` `after`) counts the member still evaluating as
    /// evaluated, as an ES module graph does (`nsh-engine`'s hot tests run
    /// it).
    #[test]
    fn development_bundles_keep_an_import_cycle_through_an_await() {
        let dir = single(
            "hot-await-cycle",
            "import { mount } from \"nsh\";\n\
             import { A } from \"./a\";\n\
             mount(A);\n",
        );
        std::fs::write(
            dir.join("store.ts"),
            "export const value: string = await Promise.resolve(\"ready\");\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("a.tsx"),
            "import { Text } from \"nsh\";\n\
             import { value } from \"./store\";\n\
             import { B } from \"./b\";\n\
             export const label = \"A\";\n\
             export const A = () => <Text>{label}{value}<B /></Text>;\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.tsx"),
            "import { Text } from \"nsh\";\n\
             import { label } from \"./a\";\n\
             export const B = () => <Text>{label}</Text>;\n",
        )
        .unwrap();
        let hot = bundle_hot(&dir.join("App.tsx"), &[]).unwrap();
        let (code, _) = hot.script();
        let waits = |id: &str| {
            hot.modules
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.waits.clone())
                .unwrap_or_else(|| panic!("{id} waits: {code}"))
        };
        assert!(waits("a.js").ends_with(&["store.js".to_owned(), "b.js".to_owned()]));
        assert!(waits("b.js").ends_with(&["a.js".to_owned()]));
        assert!(waits("App.js").ends_with(&["a.js".to_owned()]));
        assert!(code.contains("await __nsh_hot.start(\"App.js\""), "{code}");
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
            "__/__/__/my-lib/crates/my_components/src/auto_layout.meta"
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

    /// A native module the app loads only with a literal `import()` stays
    /// a dynamic import once bundled, split or not; the others are static.
    #[test]
    fn native_use_tells_static_imports_from_import_calls() {
        let dir = single(
            "dynamic",
            "import { mount, Text } from \"nsh\";\n\
             const zlib = () => import(\"zlib\");\n\
             mount(() => <Text>{String(zlib)}</Text>);\n",
        );
        for split in [false, true] {
            let bundle = bundle(&BundleOptions {
                entry: dir.join("App.tsx"),
                minify: true,
                split,
                ui_sets: Vec::new(),
                ..Default::default()
            })
            .unwrap();
            let uses = &bundle.native_use;
            assert!(uses.imports.contains_key("zlib"), "{}", bundle.code);
            assert!(uses.static_imports.contains("nsh"), "{}", bundle.code);
            assert!(!uses.static_imports.contains("zlib"), "{}", bundle.code);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The props the compiled JSX passes a native component and the
    /// members read off a native export, once bundled, minified or not.
    #[test]
    fn native_use_names_the_props_and_members_used() {
        let dir = single(
            "props",
            "import { Button } from \"nsh/base\";\n\
             import { mount, platform } from \"nsh\";\n\
             const big = () => platform.os === \"ios\";\n\
             mount(() => <Button title=\"Hi\" disabled={big()} onClick={() => {}} />);\n",
        );
        for minify in [false, true] {
            let bundle = bundle(&BundleOptions {
                entry: dir.join("App.tsx"),
                minify,
                split: false,
                ui_sets: vec![nsh_base::registry().into()],
                ..Default::default()
            })
            .unwrap();
            let names = |list: &[&str]| {
                Some(crate::Imported::Names(
                    list.iter().map(|s| s.to_string()).collect(),
                ))
            };
            let uses = &bundle.native_use;
            assert_eq!(
                uses.props
                    .get("nsh/base")
                    .and_then(|e| e.get("Button"))
                    .cloned(),
                names(&["disabled", "onClick", "title"]),
                "{}",
                bundle.code
            );
            assert_eq!(
                uses.members
                    .get("nsh")
                    .and_then(|e| e.get("platform"))
                    .cloned(),
                names(&["os"]),
                "{}",
                bundle.code
            );
        }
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

    #[nsh_core::prelude::module]
    struct FlatErrorCodes;

    #[nsh_core::prelude::module(flat)]
    impl FlatErrorCodes {
        /// An error code exported flat from a UI set.
        pub(crate) const EACCES: &'static str = "EACCES";
    }

    #[test]
    fn bundles_accept_constants_of_flat_modules_in_a_ui_set() {
        let mut registry = nsh_core::element::Registry::ui_set("test/flat-constants");
        registry.module::<FlatErrorCodes>();
        let ui_sets = [(&registry).into()];
        let dir = single(
            "flat-constants",
            "import { mount, Text } from \"nsh\";\n\
             import { EACCES } from \"test/flat-constants\";\n\
             mount(() => <Text>{EACCES}</Text>);\n",
        );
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

    #[test]
    fn hot_bundler_incremental_rebuild_matches_fresh_bundle_hot() {
        let dir = config_dir("hot-bundler-incremental");
        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v1</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, View } from \"nsh\";\nimport { Leaf } from \"./leaf\";\n\
             function App() { return <View><Leaf /></View>; }\nmount(App);\n",
        )
        .unwrap();
        let entry = dir.join("App.tsx");
        let mut hb = HotBundler::new(&entry, &[]).unwrap();

        let assert_matches_fresh = |got: &HotBundle, label: &str| {
            let fresh = bundle_hot(&entry, &[]).unwrap();
            assert_eq!(got.entry, fresh.entry, "{label}: entry");
            assert_eq!(got.natives, fresh.natives, "{label}: natives");
            assert_eq!(got.preloads, fresh.preloads, "{label}: preloads");
            assert_eq!(got.assets, fresh.assets, "{label}: assets");
            assert_eq!(
                got.capabilities, fresh.capabilities,
                "{label}: capabilities"
            );
            let mut got_mods: Vec<(&str, &str)> = got
                .modules
                .iter()
                .map(|m| (m.id.as_str(), m.code.as_str()))
                .collect();
            let mut fresh_mods: Vec<(&str, &str)> = fresh
                .modules
                .iter()
                .map(|m| (m.id.as_str(), m.code.as_str()))
                .collect();
            got_mods.sort();
            fresh_mods.sort();
            assert_eq!(got_mods, fresh_mods, "{label}: modules");
        };

        // 1. Initial build.
        let b1 = hb.rebuild().unwrap();
        assert_matches_fresh(&b1, "initial");

        // 2. Unchanged rebuild returns identical bundle with Unchanged patch.
        let b_same = hb.rebuild().unwrap();
        assert!(matches!(b_same.patch(&b1), HotPatch::Unchanged));

        // 3. Edit leaf module (partial scan).
        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v2</Text>; }\n",
        )
        .unwrap();
        let b2 = hb.rebuild_changed(&[dir.join("leaf.tsx")]).unwrap();
        assert_matches_fresh(&b2, "leaf-edit");
        assert!(matches!(b2.patch(&b1), HotPatch::Update { .. }));

        // 4. Add a native import (nsh/i18n) in leaf, then remove it.
        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nimport { t } from \"nsh/i18n\";\n\
             export function Leaf() { return <Text>{t(\"hello\")}</Text>; }\n",
        )
        .unwrap();
        let b3 = hb.rebuild_changed(&[dir.join("leaf.tsx")]).unwrap();
        assert_matches_fresh(&b3, "add-native");
        assert!(b3.natives.iter().any(|n| n == "nsh/i18n"));

        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v4</Text>; }\n",
        )
        .unwrap();
        let b4 = hb.rebuild_changed(&[dir.join("leaf.tsx")]).unwrap();
        assert_matches_fresh(&b4, "remove-native");
        assert!(!b4.natives.iter().any(|n| n == "nsh/i18n"));

        // 5. Syntax error recovers cleanly on next fix.
        std::fs::write(dir.join("leaf.tsx"), "export function Leaf( { broken").unwrap();
        assert!(hb.rebuild_changed(&[dir.join("leaf.tsx")]).is_err());
        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>fixed</Text>; }\n",
        )
        .unwrap();
        let b5 = hb.rebuild_changed(&[dir.join("leaf.tsx")]).unwrap();
        assert_matches_fresh(&b5, "recover-error");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_bundler_partial_rebuild_keeps_every_live_module_watched() {
        let dir = config_dir("hot-bundler-partial-watch-files");
        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v1</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, View } from \"nsh\";\nimport { Leaf } from \"./leaf\";\n\
             function App() { return <View><Leaf /></View>; }\nmount(App);\n",
        )
        .unwrap();
        let entry = dunce::canonicalize(dir.join("App.tsx")).unwrap();
        let leaf = dunce::canonicalize(dir.join("leaf.tsx")).unwrap();
        let mut hb = HotBundler::new(&entry, &[]).unwrap();
        let initial = hb.rebuild().unwrap();
        assert!(initial.watch_files.contains(&entry));
        assert!(initial.watch_files.contains(&leaf));

        std::fs::write(
            &leaf,
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v2</Text>; }\n",
        )
        .unwrap();
        let partial = hb.rebuild_changed(std::slice::from_ref(&leaf)).unwrap();
        assert!(
            partial.watch_files.contains(&entry),
            "partial rebuild dropped the entry from watch_files: {:?}",
            partial.watch_files
        );
        assert!(partial.watch_files.contains(&leaf));

        // An edit to the previously untouched entry is picked up by the next
        // incremental rebuild without an explicit hint.
        std::fs::write(
            &entry,
            "import { mount, View, Text } from \"nsh\";\nimport { Leaf } from \"./leaf\";\n\
             function App() { return <View><Leaf /><Text>entry-v3</Text></View>; }\nmount(App);\n",
        )
        .unwrap();
        let next = hb.rebuild().unwrap();
        assert!(
            next.modules
                .iter()
                .any(|module| module.code.contains("entry-v3")),
            "entry edit was not rebuilt"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_bundler_evicts_deleted_and_unimported_modules_from_transform_cache() {
        let dir = config_dir("hot-transform-cache-evict");
        std::fs::write(
            dir.join("a.tsx"),
            "import { Text } from \"nsh\";\nexport function A() { return <Text>A</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.tsx"),
            "import { Text } from \"nsh\";\nexport function B() { return <Text>B</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, View } from \"nsh\";\n\
             import { A } from \"./a\";\n\
             import { B } from \"./b\";\n\
             function App() { return <View><A /><B /></View>; }\n\
             mount(App);\n",
        )
        .unwrap();

        let entry = dir.join("App.tsx");
        let a_canon = dunce::canonicalize(dir.join("a.tsx")).unwrap();
        let b_canon = dunce::canonicalize(dir.join("b.tsx")).unwrap();
        let a_id = bundler_path(&a_canon).to_string_lossy().into_owned();
        let b_id = bundler_path(&b_canon).to_string_lossy().into_owned();

        let mut hb = HotBundler::new(&entry, &[]).unwrap();
        let _ = hb.rebuild().unwrap();
        {
            let cache = hb.transform_cache.lock().unwrap();
            assert_eq!(cache.len(), 3);
            assert!(cache.contains_key(&a_id));
            assert!(cache.contains_key(&b_id));
        }

        // Unimport `a.tsx` via incremental rebuild -> evicted from TransformCache.
        std::fs::write(
            &entry,
            "import { mount, View } from \"nsh\";\n\
             import { B } from \"./b\";\n\
             function App() { return <View><B /></View>; }\n\
             mount(App);\n",
        )
        .unwrap();
        let _ = hb.rebuild_changed(std::slice::from_ref(&entry)).unwrap();
        {
            let cache = hb.transform_cache.lock().unwrap();
            assert_eq!(cache.len(), 2);
            assert!(!cache.contains_key(&a_id));
            assert!(cache.contains_key(&b_id));
        }

        // Remove import and delete `b.tsx` from disk -> full rebuild evicts `b.tsx`.
        std::fs::write(
            &entry,
            "import { mount, View } from \"nsh\";\n\
             function App() { return <View />; }\n\
             mount(App);\n",
        )
        .unwrap();
        std::fs::remove_file(dir.join("b.tsx")).unwrap();
        let _ = hb.rebuild().unwrap();
        {
            let cache = hb.transform_cache.lock().unwrap();
            assert_eq!(cache.len(), 1);
            assert!(!cache.contains_key(&b_id));
        }

        // Config/theme change clears stale theme_gen entries and keeps only live ones.
        std::fs::write(
            dir.join("nsh.json"),
            r##"{ "name": "Evict", "tailwind": { "colors": { "brand": "#123456" } } }"##,
        )
        .unwrap();
        let _ = hb.rebuild().unwrap();
        assert_eq!(hb.theme_gen, 1);
        assert_eq!(hb.transform_cache.lock().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_bundler_tracks_assets_separately_and_detects_in_place_updates() {
        let dir = config_dir("hot-asset-stamps");
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        let make_png = |w: u32, h: u32| {
            let mut out = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
            out.extend(w.to_be_bytes());
            out.extend(h.to_be_bytes());
            out.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
            out
        };
        let icon_path = dir.join("assets/icon.png");
        let clip_path = dir.join("assets/clip.mp4");
        let extra_path = dir.join("assets/extra.png");
        std::fs::write(&icon_path, make_png(40, 30)).unwrap();
        // Large enough to exercise bounded head+tail sampling (> 8 KiB).
        let mut clip_bytes = vec![0x11u8; 32 * 1024];
        clip_bytes[32 * 1024 - 1] = 0x22;
        std::fs::write(&clip_path, &clip_bytes).unwrap();
        std::fs::write(&extra_path, make_png(16, 16)).unwrap();
        std::fs::write(
            dir.join("leaf.tsx"),
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v1</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("App.tsx"),
            "import { mount, View, Image } from \"nsh\";\n\
             import icon from \"./assets/icon.png\";\n\
             import clip from \"./assets/clip.mp4\";\n\
             import { Leaf } from \"./leaf\";\n\
             export const used = [icon, clip];\n\
             function App() { return <View><Image src={icon} /><Leaf /></View>; }\n\
             mount(App);\n",
        )
        .unwrap();

        let entry = dir.join("App.tsx");
        let leaf = dir.join("leaf.tsx");
        let mut hb = HotBundler::new(&entry, &[]).unwrap();
        let has_dims = |bundle: &HotBundle, w: u32, h: u32| {
            let script = bundle.script().0;
            script.contains(&format!("width: {w}")) && script.contains(&format!("height: {h}"))
        };
        let b1 = hb.rebuild().unwrap();
        assert_eq!(b1.assets.len(), 2);
        assert!(has_dims(&b1, 40, 30), "{}", b1.script().0);

        // Assets live in `asset_stamps`, never duplicated in `module_stamps`.
        let icon_canon = dunce::canonicalize(&icon_path).unwrap();
        let clip_canon = dunce::canonicalize(&clip_path).unwrap();
        {
            let state = hb.state.as_ref().unwrap();
            assert_eq!(state.asset_stamps.len(), 2);
            assert!(!state.module_stamps.contains_key(&icon_canon));
            assert!(!state.module_stamps.contains_key(&clip_canon));
        }

        // Editing TSX preserves asset_stamps and matches fresh bundle.
        std::fs::write(
            &leaf,
            "import { Text } from \"nsh\";\nexport function Leaf() { return <Text>v2</Text>; }\n",
        )
        .unwrap();
        let b2 = hb.rebuild_changed(std::slice::from_ref(&leaf)).unwrap();
        assert_eq!(b2.assets, b1.assets);
        assert!(has_dims(&b2, 40, 30));

        // Same-length in-place PNG overwrite detected on unhinted `rebuild()`.
        std::fs::write(&icon_path, make_png(80, 60)).unwrap();
        let b3 = hb.rebuild().unwrap();
        assert!(
            has_dims(&b3, 80, 60),
            "unhinted rebuild should pick up updated PNG dimensions: {}",
            b3.script().0
        );

        // Same-length in-place PNG overwrite detected on hinted `rebuild_changed`.
        std::fs::write(&icon_path, make_png(120, 90)).unwrap();
        let b4 = hb
            .rebuild_changed(std::slice::from_ref(&icon_path))
            .unwrap();
        assert!(
            has_dims(&b4, 120, 90),
            "hinted rebuild should pick up updated PNG dimensions: {}",
            b4.script().0
        );

        // Adding and removing asset imports updates `asset_stamps` incrementally.
        std::fs::write(
            &entry,
            "import { mount, View, Image } from \"nsh\";\n\
             import extra from \"./assets/extra.png\";\n\
             import { Leaf } from \"./leaf\";\n\
             export const used = [extra];\n\
             function App() { return <View><Image src={extra} /><Leaf /></View>; }\n\
             mount(App);\n",
        )
        .unwrap();
        let b5 = hb.rebuild_changed(std::slice::from_ref(&entry)).unwrap();
        assert_eq!(b5.assets, vec![PathBuf::from("assets/extra.png")]);
        assert_eq!(hb.state.as_ref().unwrap().asset_stamps.len(), 1);

        // Deleting a tracked asset invalidates and reports an error rather than returning stale cache.
        std::fs::remove_file(&extra_path).unwrap();
        assert!(hb.rebuild().is_err());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_bundler_unresolved_import_recovery_preserves_assets_and_natives() {
        let dir = config_dir("hot-unresolved-recovery");
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(32u32.to_be_bytes());
        png.extend(24u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let icon_path = dir.join("assets/icon.png");
        std::fs::write(&icon_path, &png).unwrap();

        let leaf_path = dir.join("leaf.tsx");
        std::fs::write(
            &leaf_path,
            "import { View, Image, Text } from \"nsh\";\n\
             import { Buffer } from \"buffer\";\n\
             import icon from \"./assets/icon.png\";\n\
             export function Leaf() {\n\
               return <View><Image src={icon} /><Text>{Buffer.from(\"ok\").toString()}</Text></View>;\n\
             }\n",
        )
        .unwrap();

        let good_app = "import { mount, View } from \"nsh\";\n\
                        import { Leaf } from \"./leaf\";\n\
                        function App() { return <View><Leaf /></View>; }\n\
                        mount(App);\n";
        let broken_app = "import { mount, View } from \"nsh\";\n\
                          import { Leaf } from \"missing-pkg\";\n\
                          function App() { return <View><Leaf /></View>; }\n\
                          mount(App);\n";
        let entry = dir.join("App.tsx");
        std::fs::write(&entry, good_app).unwrap();

        let icon_canon = dunce::canonicalize(&icon_path).unwrap();
        let leaf_canon = dunce::canonicalize(&leaf_path).unwrap();
        let mut hb = HotBundler::new(&entry, &[]).unwrap();
        let b1 = hb.rebuild().unwrap();
        assert_eq!(b1.assets, vec![PathBuf::from("assets/icon.png")]);
        assert!(b1.natives().iter().any(|n| n == "buffer"));
        assert!(b1.watch_files.contains(&leaf_canon));
        assert!(b1.watch_files.contains(&icon_canon));

        // 1. Typo introducing an unresolved bare package import must fail the
        //    incremental hot rebuild with the same diagnostic as a full build.
        std::fs::write(&entry, broken_app).unwrap();
        let err = hb
            .rebuild_changed(std::slice::from_ref(&entry))
            .unwrap_err()
            .plain;
        assert!(err.contains("missing-pkg"), "{err}");

        // 2. Fixing the typo with a hinted rebuild must keep leaf's assets and
        //    native module dependencies intact.
        let fixed_app = "import { mount, View, Text } from \"nsh\";\n\
                         import { Leaf } from \"./leaf\";\n\
                         function App() { return <View><Leaf /><Text>recovered</Text></View>; }\n\
                         mount(App);\n";
        std::fs::write(&entry, fixed_app).unwrap();
        let b2 = hb.rebuild_changed(std::slice::from_ref(&entry)).unwrap();
        assert_eq!(
            b2.assets,
            vec![PathBuf::from("assets/icon.png")],
            "recovering from an unresolved import must not drop untouched leaf assets"
        );
        assert!(
            b2.natives().iter().any(|n| n == "buffer"),
            "recovering from an unresolved import must not drop untouched leaf natives: {:?}",
            b2.natives()
        );
        assert!(b2.watch_files.contains(&leaf_canon));
        assert!(b2.watch_files.contains(&icon_canon));

        // 3. Unresolved dynamic import must also fail the incremental rebuild,
        //    and reverting back to the exact previous file contents must
        //    rebuild cleanly without a hint.
        std::fs::write(
            &entry,
            "import { mount, View, Text } from \"nsh\";\n\
             function App() { return <View><Text onPress={() => import(\"missing-dyn-pkg\")}>go</Text></View>; }\n\
             mount(App);\n",
        )
        .unwrap();
        let dyn_err = hb.rebuild().unwrap_err().plain;
        assert!(dyn_err.contains("missing-dyn-pkg"), "{dyn_err}");
        std::fs::write(&entry, fixed_app).unwrap();
        let b3 = hb.rebuild().unwrap();
        assert_eq!(b3.assets, vec![PathBuf::from("assets/icon.png")]);
        assert!(b3.natives().iter().any(|n| n == "buffer"));
        assert!(b3.watch_files.contains(&leaf_canon));
        assert!(b3.watch_files.contains(&icon_canon));

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Run with `cargo test --release -p nsh-bundler --lib bundle::tests::bench_hot_incremental_rebuild -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_hot_incremental_rebuild() {
        let dir = config_dir("bench-hot-incremental");
        let n_files = 80usize;
        let mut imports = String::new();
        let mut children = String::new();
        for i in 0..n_files {
            imports.push_str(&format!("import {{ Comp{i} }} from \"./c{i}\";\n"));
            children.push_str(&format!("<Comp{i} />"));
            std::fs::write(
                dir.join(format!("c{i}.tsx")),
                format!(
                    "import {{ View, Text, signal }} from \"nsh\";\n\
                     export function Comp{i}() {{\n\
                       const s = signal({i});\n\
                       return <View class=\"flex-row items-center gap-2 p-2 bg-white rounded-md\">\
                         <Text class=\"text-sm font-medium text-neutral-900\">Item {i}: {{() => s.get()}}</Text>\
                         <Text class=\"text-xs text-neutral-500\">Subtitle {i}</Text>\
                       </View>;\n\
                     }}\n"
                ),
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("App.tsx"),
            format!(
                "import {{ mount, View }} from \"nsh\";\n{imports}\
                 function App() {{ return <View class=\"flex-col p-4\">{children}</View>; }}\n\
                 mount(App);\n"
            ),
        )
        .unwrap();
        let entry = dir.join("App.tsx");
        let target = dir.join("c0.tsx");

        // Warm up HotBundler with initial full build.
        let mut hb = HotBundler::new(&entry, &[]).unwrap();
        let _ = hb.rebuild().unwrap();

        let edits = 5usize;
        let mut old_total = std::time::Duration::ZERO;
        let mut new_total = std::time::Duration::ZERO;
        for step in 0..edits {
            std::fs::write(
                &target,
                format!(
                    "import {{ View, Text, signal }} from \"nsh\";\n\
                     export function Comp0() {{\n\
                       const s = signal({step});\n\
                       return <View class=\"flex-row items-center gap-2 p-2 bg-white rounded-md\">\
                         <Text class=\"text-sm font-medium text-neutral-900\">Edited {step}: {{() => s.get()}}</Text>\
                         <Text class=\"text-xs text-neutral-500\">Subtitle 0</Text>\
                       </View>;\n\
                     }}\n"
                ),
            )
            .unwrap();

            let t0 = Instant::now();
            let fresh = bundle_hot(&entry, &[]).unwrap();
            old_total += t0.elapsed();

            let t1 = Instant::now();
            let inc = hb.rebuild_changed(std::slice::from_ref(&target)).unwrap();
            new_total += t1.elapsed();
            assert_eq!(fresh.modules.len(), inc.modules.len());
        }
        println!(
            "HMR rebuild ({n_files} TSX modules, 1 file edited, avg of {edits}): fresh_bundle_hot={:?}, hot_bundler_incremental={:?}, speedup={:.2}x",
            old_total / edits as u32,
            new_total / edits as u32,
            old_total.as_secs_f64() / new_total.as_secs_f64().max(1e-12)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Run with `cargo test --release -p nsh-bundler --lib bundle::tests::bench_hot_incremental_rebuild_with_assets -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_hot_incremental_rebuild_with_assets() {
        let dir = config_dir("bench-hot-incremental-assets");
        let assets_dir = dir.join("assets");
        std::fs::create_dir_all(&assets_dir).unwrap();

        // 40 static assets x 5 MiB = 200 MiB (20 PNG images + 20 MP4 clips).
        let n_assets = 40usize;
        let asset_size = 5 * 1024 * 1024usize;
        let mut png_buf = vec![0u8; asset_size];
        let mut png_hdr = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png_hdr.extend(640u32.to_be_bytes());
        png_hdr.extend(480u32.to_be_bytes());
        png_hdr.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png_buf[..png_hdr.len()].copy_from_slice(&png_hdr);
        let mp4_buf = vec![0x42u8; asset_size];

        let mut asset_imports = String::new();
        let mut asset_refs = String::new();
        for i in 0..n_assets {
            if i < n_assets / 2 {
                let name = format!("img{i}.png");
                png_buf[asset_size - 1] = i as u8;
                std::fs::write(assets_dir.join(&name), &png_buf).unwrap();
                asset_imports.push_str(&format!("import a{i} from \"./assets/{name}\";\n"));
            } else {
                let name = format!("clip{i}.mp4");
                std::fs::write(assets_dir.join(&name), &mp4_buf).unwrap();
                asset_imports.push_str(&format!("import a{i} from \"./assets/{name}\";\n"));
            }
            if i > 0 {
                asset_refs.push_str(", ");
            }
            asset_refs.push_str(&format!("a{i}"));
        }

        let n_files = 80usize;
        let mut imports = String::new();
        let mut children = String::new();
        for i in 0..n_files {
            imports.push_str(&format!("import {{ Comp{i} }} from \"./c{i}\";\n"));
            children.push_str(&format!("<Comp{i} />"));
            std::fs::write(
                dir.join(format!("c{i}.tsx")),
                format!(
                    "import {{ View, Text, signal }} from \"nsh\";\n\
                     export function Comp{i}() {{\n\
                       const s = signal({i});\n\
                       return <View class=\"flex-row items-center gap-2 p-2 bg-white rounded-md\">\
                         <Text class=\"text-sm font-medium text-neutral-900\">Item {i}: {{() => s.get()}}</Text>\
                         <Text class=\"text-xs text-neutral-500\">Subtitle {i}</Text>\
                       </View>;\n\
                     }}\n"
                ),
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("App.tsx"),
            format!(
                "import {{ mount, View }} from \"nsh\";\n{asset_imports}{imports}\
                 export const allAssets = [{asset_refs}];\n\
                 function App() {{ return <View class=\"flex-col p-4\">{children}</View>; }}\n\
                 mount(App);\n"
            ),
        )
        .unwrap();
        let entry = dir.join("App.tsx");
        let target = dir.join("c0.tsx");

        let t_init = Instant::now();
        let mut hb = HotBundler::new(&entry, &[]).unwrap();
        let init_bundle = hb.rebuild().unwrap();
        let init_elapsed = t_init.elapsed();
        assert_eq!(init_bundle.assets.len(), n_assets);

        let edits = 5usize;
        let mut fresh_total = std::time::Duration::ZERO;
        let mut hinted_total = std::time::Duration::ZERO;
        let mut unhinted_total = std::time::Duration::ZERO;
        for step in 0..edits {
            std::fs::write(
                &target,
                format!(
                    "import {{ View, Text, signal }} from \"nsh\";\n\
                     export function Comp0() {{\n\
                       const s = signal({step});\n\
                       return <View class=\"flex-row items-center gap-2 p-2 bg-white rounded-md\">\
                         <Text class=\"text-sm font-medium text-neutral-900\">Hinted {step}: {{() => s.get()}}</Text>\
                         <Text class=\"text-xs text-neutral-500\">Subtitle 0</Text>\
                       </View>;\n\
                     }}\n"
                ),
            )
            .unwrap();

            let t0 = Instant::now();
            let fresh = bundle_hot(&entry, &[]).unwrap();
            fresh_total += t0.elapsed();

            let t1 = Instant::now();
            let inc = hb.rebuild_changed(std::slice::from_ref(&target)).unwrap();
            hinted_total += t1.elapsed();
            assert_eq!(fresh.modules.len(), inc.modules.len());
            assert_eq!(inc.assets.len(), n_assets);

            std::fs::write(
                &target,
                format!(
                    "import {{ View, Text, signal }} from \"nsh\";\n\
                     export function Comp0() {{\n\
                       const s = signal({step});\n\
                       return <View class=\"flex-row items-center gap-2 p-2 bg-white rounded-md\">\
                         <Text class=\"text-sm font-medium text-neutral-900\">Unhinted {step}: {{() => s.get()}}</Text>\
                         <Text class=\"text-xs text-neutral-500\">Subtitle 0</Text>\
                       </View>;\n\
                     }}\n"
                ),
            )
            .unwrap();

            let t2 = Instant::now();
            let inc_unhinted = hb.rebuild().unwrap();
            unhinted_total += t2.elapsed();
            assert_eq!(fresh.modules.len(), inc_unhinted.modules.len());
            assert_eq!(inc_unhinted.assets.len(), n_assets);
        }
        println!(
            "HMR rebuild ({n_files} TSX modules + {n_assets}x5MiB=200MiB assets, 1 TSX edited, avg of {edits}): \
             initial={init_elapsed:?}, fresh_bundle_hot={:?}, hot_hinted={:?}, hot_unhinted={:?}",
            fresh_total / edits as u32,
            hinted_total / edits as u32,
            unhinted_total / edits as u32,
        );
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

#[cfg(test)]
mod side_effects_tests {
    use super::{BundleOptions, HotBundler, bundle};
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
        let mut bundler = HotBundler::new(&entry, &[]).unwrap();
        let hot = bundler.rebuild().unwrap();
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
        let mut bundler = HotBundler::with_options(&opts).unwrap();

        // 1. Initial build succeeds despite broken JSX in Broken.meta.tsx.
        let b1 = bundler.rebuild().unwrap();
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
            broken_mod
                .code
                .contains("function __nshDesignCompileError()"),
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
        let b2 = bundler
            .rebuild_changed(std::slice::from_ref(&good_path))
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
        let b3 = bundler
            .rebuild_changed(std::slice::from_ref(&good_path))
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
        let b4 = bundler
            .rebuild_changed(std::slice::from_ref(&broken_path))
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
        let mut bundler = HotBundler::with_options(&opts).unwrap();

        // 1. FutureBadge.tsx does not exist yet -> isolated via \0nsh-missing: stub.
        let b1 = bundler.rebuild().unwrap();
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
        let b2 = bundler
            .rebuild_changed(std::slice::from_ref(&future_badge))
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
                && broken_mod
                    .code
                    .contains("const Broken = __nshDesignCompileError")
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
        std::fs::write(
            &stage,
            "export default function Stage() { return <View><Text>broken\n",
        )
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
            assert!(release.is_err(), "{label}: release bundle() must fail hard");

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

    #[test]
    fn hot_bundler_preloads_hybrid_native_modules() {
        let dir = temp_dir("hot-hybrid-preloads");
        let pkg = dir.join("packages/tinto_primitives");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::write(
            pkg.join("nsh.json"),
            r#"{
  "name": "tinto_primitives",
  "version": "0.1.0",
  "exports": { "tinto/primitives": "src/index.tsx" }
}"#,
        )
        .unwrap();
        std::fs::write(
            pkg.join("src/index.tsx"),
            "import { Row } from \"tinto/primitives\";\n\
             export function Wrapper() { return Row; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("nsh.json"),
            r#"{
  "name": "HybridHotApp",
  "dependencies": {
    "tinto_primitives": { "path": "./packages/tinto_primitives" }
  }
}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("nsh.lock"),
            r#"{
  "version": 2,
  "packages": [
    {
      "name": "tinto_primitives",
      "version": "0.1.0",
      "path": "./packages/tinto_primitives",
      "exports": { "tinto/primitives": "src/index.tsx" }
    }
  ]
}"#,
        )
        .unwrap();
        let entry = dir.join("App.tsx");
        std::fs::write(
            &entry,
            "import { Wrapper, Col } from \"tinto/primitives\";\n\
             export const out = [Wrapper, Col];\n",
        )
        .unwrap();

        let ui_sets = vec![tinto_primitives_set()];
        let mut bundler = HotBundler::new(&entry, &ui_sets).unwrap();
        let first = bundler.rebuild().unwrap();
        assert!(
            first.natives().iter().any(|s| s == "tinto/primitives"),
            "HotBundler must record hybrid native specifier in natives: {:?}",
            first.natives()
        );
        let (script, _) = first.script();
        assert!(
            script.contains("from \"tinto/primitives\";"),
            "HotBundle::script() must preload hybrid native specifier:\n{}",
            &script[..script.len().min(600)]
        );
        assert!(
            script.contains("\"tinto/primitives\": {"),
            "HotBundle::script() must include hybrid native specifier in __nsh_hot.start natives map:\n{}",
            &script[..script.len().min(600)]
        );

        // Incremental rebuild after editing App.tsx must preserve hybrid preload.
        std::fs::write(
            &entry,
            "import { Wrapper, Col } from \"tinto/primitives\";\n\
             export const out = [Wrapper, Col, 2];\n",
        )
        .unwrap();
        let second = bundler.rebuild().unwrap();
        let (script2, _) = second.script();
        assert!(
            script2.contains("\"tinto/primitives\": {"),
            "incremental HotBundler rebuild must preserve hybrid native preload"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
