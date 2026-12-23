use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use notify::{RecursiveMode, Watcher};
use nsh_dev::{
    ClientEvent, DevServer,
    protocol::{HostPlatform, WS_PATH},
};

use crate::{build, logger, ui};

/// File events arriving within this window are coalesced into one rebuild,
/// or into a restart when one of them changes the app's Rust code.
const DEBOUNCE: Duration = Duration::from_millis(30);

/// How long a direct-notify file fingerprint is remembered to deduplicate the
/// trailing OS filesystem watcher event for that exact write.
const DIRECT_DEDUP_TTL: Duration = Duration::from_secs(2);

/// An event waking [`DevSession::watch_until`]: either an OS filesystem event
/// (debounced by [`DEBOUNCE`]) or a direct tool notification from
/// `POST /__nsh_notify` (rebuilt immediately with zero debounce).
#[derive(Debug)]
enum WatchMsg {
    Fs(notify::Event),
    Direct(Vec<PathBuf>),
    RpcRebuild,
    RpcShutdown,
}

impl WatchMsg {
    #[cfg(test)]
    fn paths(&self) -> &[PathBuf] {
        match self {
            WatchMsg::Fs(event) => &event.paths,
            WatchMsg::Direct(paths) => paths,
            WatchMsg::RpcRebuild | WatchMsg::RpcShutdown => &[],
        }
    }
}

/// Content fingerprint of a file at the moment a direct notify triggered its rebuild.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectFileStamp {
    len: u64,
    hash: u64,
}

impl DirectFileStamp {
    fn of(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        Some(Self {
            len: bytes.len() as u64,
            hash: h.finish(),
        })
    }
}

/// Tracks recently rebuilt direct-notify files by canonical path + content hash
/// so trailing OS watcher events for the exact same write are skipped while any
/// subsequent edit to the same file is never dropped.
#[derive(Default)]
struct RecentDirect {
    entries: HashMap<PathBuf, (DirectFileStamp, Instant)>,
}

impl RecentDirect {
    fn canonical(path: &Path) -> PathBuf {
        dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn record(&mut self, paths: &[PathBuf], now: Instant) {
        self.prune(now);
        for path in paths {
            let canon = Self::canonical(path);
            if let Some(stamp) = DirectFileStamp::of(&canon) {
                self.entries.insert(canon, (stamp, now));
            }
        }
    }

    fn is_duplicate(&mut self, paths: &[PathBuf], now: Instant) -> bool {
        self.prune(now);
        if paths.is_empty() {
            return false;
        }
        paths.iter().all(|path| {
            let canon = Self::canonical(path);
            let Some(&(recorded, _)) = self.entries.get(&canon) else {
                return false;
            };
            DirectFileStamp::of(&canon) == Some(recorded)
        })
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, &mut (_, at)| now.saturating_duration_since(at) <= DIRECT_DEDUP_TTL);
    }
}

/// A running dev server plus the source watcher feeding it.
pub(crate) struct DevSession {
    entry: PathBuf,
    src_dir: PathBuf,
    /// The app's directory (`nsh.json`, `locales/`, assets), which may
    /// sit above `src_dir` when `nsh.json` names `"entry"`.
    app_dir: PathBuf,
    /// Directories `nsh.json`'s `"watch"` skips: events inside them are
    /// not the app's.
    watch_ignored: Vec<PathBuf>,
    /// Whether this session serves minified release JS bundles instead of hot
    /// bundles (`--release` outside design mode).
    release_bundle: bool,
    /// Allow importing design-only modules (`*.design.{ts,tsx}`, `*.meta.{ts,tsx}`):
    /// true ONLY when running as a design host (`NSH_DESIGN_SOCKET` set).
    allow_design_modules: bool,
    /// The platform ID shared with the host for this run.
    app_id: Option<String>,
    server: DevServer,
    /// Whether other machines may connect.
    devices: Arc<Devices>,
    /// The modules of the last development build whose update went out
    /// (also when its bytecode then failed to compile): updates are
    /// computed against it.
    hot: std::cell::RefCell<Option<nsh_bundler::HotBundle>>,
    /// Persistent incremental hot bundler reused across edits.
    hot_bundler: std::cell::RefCell<Option<nsh_bundler::HotBundler>>,
    /// Cached `(code, source_map)` of the last `hot.script()` so unchanged
    /// rebuilds skip re-joining all modules and source maps.
    last_script: std::cell::RefCell<Option<(String, Option<String>)>>,
    /// Files read by the last good build (imports may be outside the app).
    watch_files: std::cell::RefCell<HashSet<PathBuf>>,
    /// The directories outside the app the last good build's
    /// `import.meta.glob` patterns search, with their patterns: a watcher
    /// of their own reports the files they match ([`glob_watcher`]).
    glob_dirs: Arc<Mutex<Vec<nsh_bundler::GlobDir>>>,
    /// Every `import.meta.glob` pattern the last good build searched, in
    /// the app or outside it: a new or changed file one matches triggers a
    /// rebuild even when it is not yet in `watch_files`.
    glob_patterns: std::cell::RefCell<Vec<nsh_bundler::GlobDir>>,
    /// Good builds so far: the first one is "built", the next "rebuilt".
    builds: Cell<u32>,
    /// Whether the last build failed; when true, fall back to directory-level
    /// source matching so creating a missing imported file recovers.
    build_failed: Cell<bool>,
    /// The running build's step ([`Self::rebuild_with`]).
    building: std::cell::RefCell<Option<ui::Step>>,
    /// A Rust app (`nsh.json` `"root"`): nothing to bundle, the hosts run
    /// its root; the session serves its assets, its web page and its logs.
    rust_root: bool,
    /// Active build context for asset filtering, aliases, and compile-time defines.
    context: nsh_core::element::BuildContext,
    /// Scratch directory for generated pruned manifests served during `nsh run`.
    context_assets_dir: PathBuf,
    /// The token `nsh test --attach` drives the session's hosts with, kept
    /// where that command finds it while the session runs.
    _attach: Option<crate::dev_port::AttachFile>,
    /// Copy of the attach token emitted via `dev/ready` & `dev/status` in JSON-RPC mode.
    attach_token: Option<String>,
    /// The extension packages run on top of the app (`nsh run
    /// --extension`), by entry, and the API the app offers them.
    extensions: Vec<PathBuf>,
    extension_api: Option<nsh_package::ApiVersion>,
    /// The extensions the hosts run: one that changes reloads the app, as
    /// a module cannot be unloaded and its `activate` ran.
    published_extensions: std::cell::RefCell<Vec<nsh_dev::protocol::DevExtension>>,
}

/// `nsh run --auto-reload` / `nsh dev --auto-reload`: hosts apply each
/// build as it comes instead of offering "Update ready · Reload".
static AUTO_RELOAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes development sessions started from now on reload their hosts
/// on every build ([`DevServer::set_auto_reload`]).
pub(crate) fn set_auto_reload(on: bool) {
    AUTO_RELOAD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Where a dev server listens.
#[derive(Clone, Copy)]
pub(crate) struct Listen {
    /// Its port, zero for one the OS allocates.
    pub(crate) port: u16,
    pub(crate) host: Ipv4Addr,
}

impl Listen {
    pub(crate) fn new(port: u16, network: bool) -> Self {
        let host = if network {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        Self { port, host }
    }
}

impl DevSession {
    /// Starts the server and publishes the first build (or its error).
    /// Hosts run the app with `limits` as an embedding app that sets them
    /// would (`--limits`), or with none, as an app on its own; the web page
    /// it serves runs it in `idiom` (`--idiom`, `nsh.json` `dev.idiom`), or
    /// in the one the browser measures.
    #[cfg(test)]
    pub(crate) fn start(
        entry: &Path,
        listen: Listen,
        release: bool,
        limits: Option<nsh_core::js::HostLimits>,
        idiom: Option<crate::run::DevIdiom>,
    ) -> anyhow::Result<DevSession> {
        Self::start_with_context(
            entry,
            listen,
            release,
            limits,
            idiom,
            nsh_core::element::BuildContext::new(),
            None,
        )
    }

    /// Starts the server with an explicit [`nsh_core::element::BuildContext`];
    /// `app_id`: the ID the app runs with where it is not `nsh.json`'s (an
    /// Android application ID derived from it).
    pub(crate) fn start_with_context(
        entry: &Path,
        listen: Listen,
        release: bool,
        limits: Option<nsh_core::js::HostLimits>,
        idiom: Option<crate::run::DevIdiom>,
        context: nsh_core::element::BuildContext,
        app_id: Option<&str>,
    ) -> anyhow::Result<DevSession> {
        let entry = dunce::canonicalize(entry)
            .with_context(|| format!("entry not found: {}", entry.display()))?;
        // The app's directory: the entry's, or `--app`'s for an entry kept
        // outside the app, whose own directory `watch_imports` watches.
        let src_dir = dunce::canonicalize(crate::entry::app_dir(&entry))?;
        let devices = Arc::<Devices>::default();
        // The app's directory: its `nsh.json`'s, which may be above the
        // entry (`"entry"`); its assets are named from it.
        let app_dir = nsh_bundler::app_dir::app_dir_of(&entry);
        let app_dir = dunce::canonicalize(&app_dir).unwrap_or(app_dir);
        let context_assets_dir = app_dir.join(".nsh").join("context-assets");
        // What its `"watch"` leaves out of the watcher.
        let config = crate::package::read_config_or_default_on_parse_error(&entry)?;
        let watch_ignored = ignored_dirs(&config.watch.ignore, &app_dir);
        let server = start_server(listen, &app_dir, devices.clone())?;
        let initial_assets = build::package_assets(&src_dir)?;
        let initial_served = build::resolve_assets_for_context(&initial_assets, &context)?;
        server.serve_files(materialize_dev_assets(
            &initial_served,
            &context_assets_dir,
        )?);
        server.install_commands(install_commands(&app_dir));
        server.set_limits(limits.map(|l| l.to_string()));
        server.set_auto_reload(AUTO_RELOAD.load(std::sync::atomic::Ordering::Relaxed));
        // `nsh test --attach` drives the hosts that take its steps, from this
        // machine, with the token only this user reads.
        let attach = match crate::dev_port::AttachFile::new(server.local_addr().port()) {
            Ok(attach) => {
                server.set_attach_token(Some(attach.token().to_owned()));
                Some(attach)
            }
            Err(err) => {
                ui::warn(format!(
                    "nsh test --attach cannot drive this session: {err:#}"
                ));
                None
            }
        };
        // Browsers too, when there is a web runtime to serve (`nsh run
        // --target web` builds it in a checkout).
        let rust_root = crate::rust_app::is_root(&entry);
        let extensions = crate::extension::dev_entries();
        let extension_api = if extensions.is_empty() {
            None
        } else {
            let config = crate::package::read_config(&entry)?;
            match crate::updater::extension_api(&config)? {
                Some(api) => Some(api),
                None => anyhow::bail!(
                    "--extension: the app declares no extension API (nsh.json \"extensions\": {{ \"api\" }})"
                ),
            }
        };
        if let Ok(Some(runtime)) = crate::runtime::web(crate::runtime::WebKind::Dev, false) {
            let (page, files) = crate::web::with_page_host(
                crate::web::dev_host(&runtime, rust_root)?,
                &entry,
                idiom,
            )?;
            server.serve_web(page, files);
        }
        let design_socket = std::env::var_os(nsh_core::runtime::design::SOCKET);
        let allow_design_modules = design_socket.as_deref().is_some_and(|v| !v.is_empty());
        let release_bundle = use_release_bundle(release, design_socket.as_deref());
        let attach_token = attach.as_ref().map(|a| a.token().to_owned());
        let session = DevSession {
            entry,
            src_dir,
            app_dir,
            watch_ignored,
            release_bundle,
            allow_design_modules,
            app_id: app_id.map(str::to_owned),
            server,
            devices,
            hot: Default::default(),
            hot_bundler: Default::default(),
            last_script: Default::default(),
            watch_files: Default::default(),
            glob_dirs: Default::default(),
            glob_patterns: Default::default(),
            builds: Cell::new(0),
            build_failed: Cell::new(false),
            building: Default::default(),
            rust_root,
            context,
            context_assets_dir,
            _attach: attach,
            attach_token,
            extensions,
            extension_api,
            published_extensions: Default::default(),
        };
        crate::dev_rpc::emit_ready(
            session.port(),
            &session.local_url(),
            &session.web_url(),
            session.attach_token.as_deref(),
            &session.app_dir,
            &session.entry,
        );
        session.rebuild();
        // A Rust app's hosts that connect (the terminal's) run the root
        // they were built with: the server tells them so.
        if session.rust_root {
            session.server.publish_root();
        }
        Ok(session)
    }

    /// Shows the step `label` until a host connects (its `• … connected`
    /// line) or the session ends.
    pub(crate) fn until_connected(&self, label: String) {
        *self.devices.starting() = Some(ui::Step::start(label));
    }

    /// The port the dev server listens on.
    pub(crate) fn port(&self) -> u16 {
        self.server.local_addr().port()
    }

    /// The session's dev server.
    pub(crate) fn server(&self) -> &DevServer {
        &self.server
    }

    /// WebSocket URL for hosts on this machine.
    pub(crate) fn local_url(&self) -> String {
        format!("ws://{}{WS_PATH}", self.local_endpoint())
    }

    /// WebSocket URL for a host reaching the server through `127.0.0.1`
    /// (such as an Android device over `adb reverse`).
    pub(crate) fn loopback_url(&self) -> String {
        format!("ws://{}:{}{WS_PATH}", Ipv4Addr::LOCALHOST, self.port())
    }

    /// The web host's page for browsers on this machine.
    pub(crate) fn web_url(&self) -> String {
        format!("http://{}/", self.local_endpoint())
    }

    fn local_endpoint(&self) -> SocketAddr {
        let addr = self.server.local_addr();
        if addr.ip().is_unspecified() {
            SocketAddr::from((Ipv4Addr::LOCALHOST, addr.port()))
        } else {
            addr
        }
    }

    /// The web host's page for a device on this network (a TV): at this
    /// machine's first LAN address, else (no network) at loopback.
    pub(crate) fn device_web_url(&self) -> String {
        let port = self.server.local_addr().port();
        match self.network_ips().first() {
            Some(ip) => format!("http://{ip}:{port}/"),
            None => self.web_url(),
        }
    }

    /// Serves the web host's page of a Tizen web app instead of the web's:
    /// with the TV shim, in the TV idiom (`tizen_web::dev_page`).
    pub(crate) fn serve_tv_page(&self) -> anyhow::Result<()> {
        let runtime =
            crate::runtime::web(crate::runtime::WebKind::Dev, false)?.context("no web runtime")?;
        let page = crate::tizen_web::dev_page(crate::web::dev_host(&runtime, self.rust_root)?);
        let (page, files) = crate::web::with_page_host(page, &self.entry, None)?;
        self.server.serve_web(page, files);
        Ok(())
    }

    /// This machine's addresses other machines reach the server on.
    fn network_ips(&self) -> Vec<Ipv4Addr> {
        match self.server.local_addr().ip() {
            std::net::IpAddr::V4(ip) if ip.is_unspecified() => lan_ips(),
            std::net::IpAddr::V4(ip) if !ip.is_loopback() => vec![ip],
            _ => Vec::new(),
        }
    }

    /// Prints where hosts can connect.
    pub(crate) fn print_urls(&self) {
        let port = self.server.local_addr().port();
        ui::note(format!("dev server {}", self.local_url()));
        let web = self.server.serves_web();
        if web {
            ui::detail(format!("browsers: {}", self.web_url()));
        }
        for ip in self.network_ips() {
            ui::detail(format!(
                "devices on this network: ws://{ip}:{port}{WS_PATH}"
            ));
            if web {
                ui::detail(format!("browsers on this network: http://{ip}:{port}/"));
            }
        }
    }

    /// Prints the page browsers open (`nsh run --target web`): the one
    /// address to open here, and dimmed, the same on this network (phones).
    pub(crate) fn print_web_url(&self) {
        let port = self.server.local_addr().port();
        ui::note(format!("open in a browser: {}", ui::link(&self.web_url())));
        if let Some(ip) = self.network_ips().first() {
            ui::detail(ui::dim(format!("on this network: http://{ip}:{port}/")));
        }
    }

    /// Rebuilds on source changes until `stop` returns true.
    pub(crate) fn watch(&self, stop: impl FnMut() -> anyhow::Result<bool>) -> anyhow::Result<()> {
        let result = self.watch_until(stop);
        self.devices.starting().take();
        // The session is over: its hosts going away (stopped by the
        // command, or with the server) is no news.
        self.devices.closing.store(true, Ordering::Relaxed);
        result
    }

    fn watch_until(&self, mut stop: impl FnMut() -> anyhow::Result<bool>) -> anyhow::Result<()> {
        let (tx, rx) = mpsc::channel::<WatchMsg>();
        let direct_tx = tx.clone();
        self.server.set_notify_handler(move |files| {
            let _ = direct_tx.send(WatchMsg::Direct(files));
        });
        let rpc_status = Arc::new(Mutex::new(crate::dev_rpc::DevStatusSnapshot {
            port: self.port(),
            ws_url: self.local_url(),
            http_url: self.web_url(),
            attach_token: self.attach_token.clone(),
            builds: self.builds.get(),
            build_failed: self.build_failed.get(),
            clients: self.server.clients(),
        }));
        if crate::dev_rpc::is_json_rpc() {
            let rpc_tx = tx.clone();
            let rpc_status_reader = Arc::clone(&rpc_status);
            let _ = std::thread::Builder::new()
                .name("nsh-dev-rpc-stdin".to_owned())
                .spawn(move || {
                    use std::io::BufRead as _;
                    let stdin = std::io::stdin();
                    for line in stdin.lock().lines() {
                        let Ok(line) = line else { break };
                        let (resp, action) = crate::dev_rpc::handle_rpc_line(&line, || {
                            rpc_status_reader
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone()
                        });
                        if let Some(frame) = resp {
                            crate::dev_rpc::write_frame(&frame);
                        }
                        match action {
                            crate::dev_rpc::RpcAction::None => {}
                            crate::dev_rpc::RpcAction::NotifyFiles(files) => {
                                let _ = rpc_tx.send(WatchMsg::Direct(files));
                            }
                            crate::dev_rpc::RpcAction::Rebuild => {
                                let _ = rpc_tx.send(WatchMsg::RpcRebuild);
                            }
                            crate::dev_rpc::RpcAction::Shutdown => {
                                let _ = rpc_tx.send(WatchMsg::RpcShutdown);
                                break;
                            }
                        }
                    }
                });
        }
        let glob_tx = tx.clone();
        let mut globbed = glob_watcher(self.glob_dirs.clone(), glob_tx)?;
        let rust = crate::rust_app::current();
        let mut initial_roots = vec![self.src_dir.clone()];
        let mut initial_ignored = self.watch_ignored.clone();
        if let Some(app) = &rust {
            initial_roots.extend(app.watched().iter().cloned());
            if let Ok(target_dir) = app.target_dir() {
                initial_ignored.push(target_dir);
            }
        }
        let watch_filter = Arc::new(std::sync::RwLock::new(WatchFilter::new(
            initial_roots,
            initial_ignored,
        )));
        let cb_filter = watch_filter.clone();
        let fs_tx = tx.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(mut event) = event {
                    let keep = cb_filter
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .should_keep_event(&mut event);
                    if keep {
                        let _ = fs_tx.send(WatchMsg::Fs(event));
                    }
                }
            })?;
        let mut selective_roots = SelectiveRoots::new(self.watch_ignored.clone());
        selective_roots.watch_root(&mut watcher, &self.src_dir)?;
        ui::debug(format!("watching {}", ui::path(&self.src_dir)));
        // The app's Rust code: a change builds the app's hosts again.
        for dir in rust.iter().flat_map(|app| app.watched()) {
            if !dir.starts_with(&self.src_dir) {
                selective_roots.watch_root(&mut watcher, dir)?;
            }
        }
        let mut imported_dirs = HashSet::new();
        if self.app_dir != self.src_dir && imported_dirs.insert(self.app_dir.clone()) {
            watch_filter
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .add_root(&self.app_dir);
            watcher.watch(&self.app_dir, RecursiveMode::NonRecursive)?;
            ui::debug(format!("watching {}", ui::path(&self.app_dir)));
        }
        self.watch_imports(&mut watcher, &mut imported_dirs, &watch_filter)?;
        let mut glob_dirs = HashSet::new();
        watch_globs(&mut globbed, &self.glob_dirs, &mut glob_dirs);
        let mut recent_direct = RecentDirect::default();
        let mut pending: VecDeque<WatchMsg> = VecDeque::new();
        let is_rust = |p: &Path| {
            rust.as_ref()
                .is_some_and(|app| app.is_rust(p) && !app.in_watch_ignore(p))
        };
        // Whether the session starts again for a change to the app's Rust
        // code now, or goes on until a host reloads ([`Self::rust_changed`]).
        let restarts = || {
            rust.as_ref()
                .is_none_or(|app| self.rust_changed(app) == RustChange::Restart)
        };
        loop {
            if ui::stop_requested() || stop()? {
                return Ok(());
            }
            // The developer reloaded a host that offered the new build.
            if self.devices.reload.swap(false, Ordering::Relaxed) {
                return Err(crate::rust_app::Restart.into());
            }
            let msg = match pending.pop_front() {
                Some(m) => m,
                None => match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(m) => m,
                    Err(_) => continue,
                },
            };
            match msg {
                WatchMsg::RpcShutdown => {
                    crate::dev_rpc::emit_state(
                        "stopped",
                        "shutdown",
                        "Shutdown requested via JSON-RPC.",
                    );
                    return Ok(());
                }
                WatchMsg::RpcRebuild => {
                    self.rebuild();
                    {
                        let mut snap = rpc_status.lock().unwrap_or_else(|e| e.into_inner());
                        snap.builds = self.builds.get();
                        snap.build_failed = self.build_failed.get();
                        snap.clients = self.server.clients();
                    }
                    self.watch_imports(&mut watcher, &mut imported_dirs, &watch_filter)?;
                    watch_globs(&mut globbed, &self.glob_dirs, &mut glob_dirs);
                }
                WatchMsg::Direct(mut paths) => {
                    // Coalesce any immediately queued direct pings with 0 ms wait.
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            WatchMsg::Direct(more) => paths.extend(more),
                            other => pending.push_back(other),
                        }
                    }
                    if paths.iter().any(|p| is_rust(p)) {
                        if restarts() {
                            return Err(crate::rust_app::Restart.into());
                        }
                        continue;
                    }
                    let eligible: Vec<PathBuf> = paths
                        .into_iter()
                        .filter(|p| self.should_rebuild_path(p))
                        .collect();
                    if eligible.is_empty() {
                        continue;
                    }
                    recent_direct.record(&eligible, Instant::now());
                    self.rebuild_with(Some(&eligible));
                    {
                        let mut snap = rpc_status.lock().unwrap_or_else(|e| e.into_inner());
                        snap.builds = self.builds.get();
                        snap.build_failed = self.build_failed.get();
                        snap.clients = self.server.clients();
                    }
                    self.watch_imports(&mut watcher, &mut imported_dirs, &watch_filter)?;
                    watch_globs(&mut globbed, &self.glob_dirs, &mut glob_dirs);
                }
                WatchMsg::Fs(event) => {
                    // inotify reports reads too (FSEvents does not): the build's
                    // own would start the next one, forever.
                    if matches!(event.kind, notify::EventKind::Access(_)) {
                        continue;
                    }
                    let discovered = selective_roots.absorb_new_subdirs(&mut watcher, &event.paths);
                    if event
                        .paths
                        .iter()
                        .chain(discovered.iter())
                        .any(|p| is_rust(p))
                    {
                        if restarts() {
                            return Err(crate::rust_app::Restart.into());
                        }
                        continue;
                    }
                    let mut eligible: Vec<PathBuf> = event
                        .paths
                        .into_iter()
                        .chain(discovered)
                        .filter(|p| self.should_rebuild_path(p))
                        .collect();
                    if eligible.is_empty() {
                        continue;
                    }
                    if recent_direct.is_duplicate(&eligible, Instant::now()) {
                        continue;
                    }
                    // A Rust change saved with this one (a checkout, a formatter)
                    // starts the session again, which builds the TSX too: built
                    // now, it would check its imports against the old UI sets.
                    let deadline = Instant::now() + DEBOUNCE;
                    match drain_debounce(&rx, deadline, is_rust, &mut pending) {
                        DebounceOutcome::RustChanged => {
                            if restarts() {
                                return Err(crate::rust_app::Restart.into());
                            }
                            continue;
                        }
                        DebounceOutcome::Ready(extra_paths) => {
                            let more =
                                selective_roots.absorb_new_subdirs(&mut watcher, &extra_paths);
                            if more.iter().any(|p| is_rust(p)) {
                                if restarts() {
                                    return Err(crate::rust_app::Restart.into());
                                }
                                continue;
                            }
                            for p in extra_paths.into_iter().chain(more) {
                                if self.should_rebuild_path(&p) {
                                    eligible.push(p);
                                }
                            }
                        }
                    }
                    self.rebuild_with(Some(&eligible));
                    {
                        let mut snap = rpc_status.lock().unwrap_or_else(|e| e.into_inner());
                        snap.builds = self.builds.get();
                        snap.build_failed = self.build_failed.get();
                        snap.clients = self.server.clients();
                    }
                    self.watch_imports(&mut watcher, &mut imported_dirs, &watch_filter)?;
                    watch_globs(&mut globbed, &self.glob_dirs, &mut glob_dirs);
                }
            }
        }
    }

    /// The app's Rust code changed. Without a host that asks before
    /// reloading, the session starts again now. Otherwise its hosts are
    /// built anew while the running ones stay up, and the hosts offer the
    /// developer to reload ([`DevServer::restart_ready`]); a build that
    /// fails is reported to them, and the app keeps running.
    fn rust_changed(&self, app: &crate::rust_app::RustApp) -> RustChange {
        rust_change(
            self.server.prompting_clients(),
            || {
                ui::note("the app's Rust code changed: building it while the app runs");
                self.server.building();
                let phase = if self.builds.get() == 0 {
                    "initial"
                } else {
                    "rebuild"
                };
                let state = if self.builds.get() == 0 {
                    "building"
                } else {
                    "rebuilding"
                };
                crate::dev_rpc::emit_state(state, phase, "Bundling app.");
                app.prebuild()
            },
            || {
                ui::done("built the app's Rust code: reload in the app to run it");
                self.server.restart_ready();
            },
            |error| {
                ui::report(&error);
                self.server.publish_error(format!("{error:#}"));
            },
        )
    }

    /// Watch the directories of shared imports, so atomic saves and new
    /// modules work as they do inside the app. Its own tree is watched above.
    fn watch_imports(
        &self,
        watcher: &mut impl Watcher,
        watched: &mut HashSet<PathBuf>,
        watch_filter: &std::sync::RwLock<WatchFilter>,
    ) -> anyhow::Result<()> {
        for dir in self
            .watch_files
            .borrow()
            .iter()
            .filter_map(|path| path.parent())
        {
            if !dir.starts_with(&self.src_dir) && watched.insert(dir.to_path_buf()) {
                watch_filter
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .add_root(dir);
                watcher.watch(dir, RecursiveMode::NonRecursive)?;
                ui::debug(format!("watching shared source {}", ui::path(dir)));
            }
        }
        Ok(())
    }

    fn should_rebuild_path(&self, path: &Path) -> bool {
        should_rebuild_path(
            path,
            &self.src_dir,
            &self.app_dir,
            &self.watch_ignored,
            &self.watch_files.borrow(),
            &self.glob_patterns.borrow(),
            self.build_failed.get(),
        )
    }

    #[cfg(test)]
    fn should_rebuild(&self, event: &notify::Event) -> bool {
        should_rebuild(
            event,
            &self.src_dir,
            &self.app_dir,
            &self.watch_ignored,
            &self.watch_files.borrow(),
            &self.glob_patterns.borrow(),
            self.build_failed.get(),
        )
    }

    /// Serves the assets `built` imports by name, whatever their type: the
    /// app's directory itself serves only its media files. It is the one
    /// the build named them from (an entry below its app names them from
    /// the app's directory), so a literal `asset:/` URL finds what a
    /// package of the app holds.
    fn serve_assets(&self, built: &build::Built) {
        if let Some(root) = &built.asset_root {
            self.server.set_assets_root(Some(root.clone()));
        }
        match built
            .assets_for_context(&self.context)
            .and_then(|resolved| materialize_dev_assets(&resolved, &self.context_assets_dir))
        {
            Ok(files) => self.server.serve_files(files),
            Err(err) => ui::warn(format!("could not resolve context assets: {err:#}")),
        }
    }

    fn rebuild(&self) {
        self.rebuild_with(None);
    }

    fn rebuild_with(&self, changed_paths: Option<&[PathBuf]>) {
        // A Rust app has no JS: its Rust code's changes restart the session.
        if self.rust_root {
            return;
        }
        // Its spinner ends with the build's line ([`Self::published`],
        // [`Self::failed`]), or here.
        self.building.replace(Some(ui::Step::start(format!(
            "building {}",
            ui::path(&self.entry)
        ))));
        self.build(changed_paths);
        self.building.take();
    }

    fn build(&self, changed_paths: Option<&[PathBuf]>) {
        self.server.building();
        let phase = if self.builds.get() == 0 {
            "initial"
        } else {
            "rebuild"
        };
        let state = if self.builds.get() == 0 {
            "building"
        } else {
            "rebuilding"
        };
        crate::dev_rpc::emit_state(state, phase, "Bundling app.");
        let active_ctx = (!self.context.is_empty()).then_some(&self.context);
        let Some((extensions, extension_files)) = self.build_extensions() else {
            return;
        };
        // Another extension build: the app starts again with it.
        let extensions_changed = *self.published_extensions.borrow() != extensions;
        let id = || {
            // The build has already read the manifest; this id is for the
            // app info the server carries, so a race here stays best-effort.
            self.app_id
                .clone()
                .or_else(|| crate::package::app_id(&self.entry).ok())
        };
        if self.release_bundle {
            match build::compile_with_context(
                &self.entry,
                true,
                false,
                self.app_id.as_deref(),
                active_ctx,
            ) {
                Ok(built) => {
                    self.note_web_view(built.native_use.as_ref().is_none_or(|u| u.web_view));
                    self.watch_files.replace(
                        built
                            .watch_files
                            .iter()
                            .chain(&extension_files)
                            .cloned()
                            .collect(),
                    );
                    *lock(&self.glob_dirs) = built.glob_dirs.clone();
                    self.glob_patterns.replace(built.glob_patterns.clone());
                    self.serve_assets(&built);
                    let capabilities = built.capabilities_json();
                    self.published_extensions.replace(extensions.clone());
                    let summary =
                        self.summary(built.code.len(), built.bytecode.len(), built.elapsed);
                    let code_len = built.code.len();
                    let bc_len = built.bytecode.len();
                    let elapsed = built.elapsed;
                    self.server.publish(
                        built.bytecode,
                        built.code,
                        built.source_map,
                        nsh_dev::AppInfo {
                            capabilities,
                            url_schemes: built.url_schemes,
                            id: id(),
                            window: crate::package::window_json(&self.entry),
                            application: crate::package::application_json(&self.entry),
                            extensions,
                        },
                        None,
                        built.ui_sets,
                    );
                    self.published(summary, "full", elapsed, code_len, bc_len);
                }
                Err(err) => self.failed(err),
            }
            return;
        }
        let start = Instant::now();
        let hot_result: Result<nsh_bundler::HotBundle, build::BuildError> = (|| {
            let mut slot = self.hot_bundler.borrow_mut();
            let bundler = match slot.as_mut() {
                Some(b) => b,
                None => {
                    let b = nsh_bundler::HotBundler::with_options(&nsh_bundler::HotOptions {
                        entry: self.entry.clone(),
                        app_dir: crate::entry::app_dir_override().map(Path::to_path_buf),
                        ui_sets: crate::ui_sets().to_vec(),
                        context: active_ctx.cloned(),
                        allow_design_modules: self.allow_design_modules,
                    })?;
                    slot.insert(b)
                }
            };
            match changed_paths {
                Some(paths) => Ok(bundler.rebuild_changed(paths)?),
                None => Ok(bundler.rebuild()?),
            }
        })();
        match hot_result {
            Ok(hot) => {
                // Other capabilities: the app starts again under them.
                let hot_patch = self
                    .hot
                    .borrow()
                    .as_ref()
                    .filter(|previous| {
                        previous.capabilities == hot.capabilities && !extensions_changed
                    })
                    .map(|previous| hot.patch(previous));
                let cached = if matches!(hot_patch, Some(nsh_bundler::HotPatch::Unchanged)) {
                    self.last_script.borrow().clone()
                } else {
                    None
                };
                let (code, source_map) = match cached {
                    Some(cached) => cached,
                    None => {
                        let script = hot.script();
                        *self.last_script.borrow_mut() = Some(script.clone());
                        script
                    }
                };
                let built = match build::hot_built(&hot, code, source_map, start.elapsed()) {
                    Ok(built) => built,
                    Err(err) => {
                        self.failed(err);
                        return;
                    }
                };
                // The compiled `<WebView>` passes the tag `webview` to
                // `element` (`nsh_bundler::NativeUse::web_view`).
                self.note_web_view(built.code.contains("webview"));
                self.watch_files.replace(
                    built
                        .watch_files
                        .iter()
                        .chain(&extension_files)
                        .cloned()
                        .collect(),
                );
                *lock(&self.glob_dirs) = built.glob_dirs.clone();
                self.glob_patterns.replace(built.glob_patterns.clone());
                self.serve_assets(&built);
                let patch = match hot_patch {
                    Some(nsh_bundler::HotPatch::Update { code, source_map }) => {
                        Some((code, source_map))
                    }
                    // Nothing to replace; hosts still clear a build error.
                    Some(nsh_bundler::HotPatch::Unchanged) => Some(("true".to_owned(), None)),
                    Some(nsh_bundler::HotPatch::Reload) | None => None,
                };
                let capabilities = built.capabilities_json();
                let code = built.code.len();
                let mut bytecode = 0;
                // Hosts running the last build need only the update: it goes
                // out before the script compiles to bytecode.
                let kind = if self.builds.get() == 0 {
                    "initial"
                } else if patch.is_some() {
                    "hot"
                } else {
                    "full"
                };
                let published = self.server.publish_hot(
                    built.code,
                    built.source_map,
                    nsh_dev::AppInfo {
                        capabilities,
                        url_schemes: built.url_schemes,
                        id: id(),
                        window: crate::package::window_json(&self.entry),
                        application: crate::package::application_json(&self.entry),
                        extensions: extensions.clone(),
                    },
                    patch,
                    built.ui_sets,
                    |script| build::hot_bytecode(script).inspect(|b| bytecode = b.len()),
                );
                // Hosts may run its update even when its bytecode did not
                // compile: the next update is computed from it.
                *self.hot.borrow_mut() = Some(hot);
                self.published_extensions.replace(extensions);
                match published {
                    Ok(()) => {
                        let elapsed = start.elapsed();
                        let summary = self.summary(code, bytecode, elapsed);
                        self.published(summary, kind, elapsed, code, bytecode);
                    }
                    Err(err) => self.failed(err),
                }
            }
            Err(err) => self.failed(err),
        }
    }

    /// Builds the session's extensions for the API the app offers and
    /// serves their files: what the hosts run, and the files their builds
    /// read. `None` when one failed (reported to the hosts).
    fn build_extensions(&self) -> Option<(Vec<nsh_dev::protocol::DevExtension>, Vec<PathBuf>)> {
        let mut extensions = Vec::new();
        let mut files = Vec::new();
        for entry in &self.extensions {
            let api = self
                .extension_api
                .expect("an app with extensions offers an API");
            match crate::extension::compile_dev(entry, api) {
                Ok(built) => {
                    self.server.serve_files(built.assets);
                    files.extend(built.watch_files);
                    extensions.push(built.extension);
                }
                Err(err) => {
                    self.build_failed.set(true);
                    let plain = err.plain.clone();
                    ui::report(&err.into_error(entry));
                    self.server.publish_error(plain);
                    return None;
                }
            }
        }
        extensions.sort_by(|a, b| a.id.cmp(&b.id));
        Some((extensions, files))
    }

    /// Tells a Rust app's Linux development host whether the app may make
    /// a web view: by its bundle (`bundle`), or as `nsh.json` keeps
    /// `webview` ([`crate::rust_app::set_dev_bundle_web_view`]).
    fn note_web_view(&self, bundle: bool) {
        let kept = || {
            // The build has already read the manifest; this only keeps the
            // host's earlier webview decision in step with it when it can.
            crate::package::read_config(&self.entry)
                .is_ok_and(|c| c.features.iter().any(|f| f == "webview"))
        };
        crate::rust_app::set_dev_bundle_web_view(bundle || kept());
    }

    /// What the line of a good build says after its path: its sizes (`code`
    /// bytes of JS, `bytecode` bytes of bytecode, 0 when it kept the last
    /// build's) and `elapsed` the first time, then `elapsed` alone.
    fn summary(&self, code: usize, bytecode: usize, elapsed: Duration) -> String {
        if self.builds.get() == 0 {
            build::summary(code, bytecode, 0, "", elapsed)
        } else {
            ui::dim(format!("({})", ui::duration(elapsed)))
        }
    }

    /// `✓ Built App.tsx (...)`, then `✓ Rebuilt App.tsx (18ms), 2 devices`.
    fn published(
        &self,
        summary: String,
        kind: &str,
        elapsed: Duration,
        code_bytes: usize,
        bytecode_bytes: usize,
    ) {
        self.building.take();
        self.build_failed.set(false);
        let entry = ui::path(&self.entry);
        let builds = self.builds.get();
        let build_num = builds + 1;
        self.builds.set(build_num);
        let clients = self.server.clients();
        crate::dev_rpc::emit_built(
            build_num,
            kind,
            elapsed.as_millis() as u64,
            code_bytes,
            bytecode_bytes,
            clients,
        );
        crate::dev_rpc::emit_state("ready", kind, "Build ready.");
        if builds == 0 {
            return ui::done(format!("built {entry} {summary}"));
        }
        let devices = match clients {
            0 => String::new(),
            1 => ", 1 device".to_owned(),
            n => format!(", {n} devices"),
        };
        ui::done(format!("rebuilt {entry} {summary}{}", ui::dim(devices)));
    }

    fn failed(&self, err: build::BuildError) {
        self.building.take();
        self.build_failed.set(true);
        let plain = err.plain.clone();
        crate::dev_rpc::emit_compile_error(&plain);
        crate::dev_rpc::emit_state("error", "compile", &plain);
        ui::report(&err.into_error(&self.entry));
        self.server.publish_error(plain);
    }
}

impl Drop for DevSession {
    fn drop(&mut self) {
        // The server stops next.
        self.devices.closing.store(true, Ordering::Relaxed);
    }
}

/// Returns true only when `--release` is requested outside design mode.
///
/// Design-mode hosts (`NSH_DESIGN_SOCKET` non-empty) compile Rust with
/// `[profile.design]` for speed, but MUST keep hot JS bundles (JSX source
/// stamps, `__nsh_hot.component` wrappers, `propOverride`/`dev_override`,
/// and HMR) so design tools can inspect and synchronize live elements.
fn use_release_bundle(release: bool, design_socket: Option<&std::ffi::OsStr>) -> bool {
    release && !design_socket.is_some_and(|v| !v.is_empty())
}

/// Converts resolved packaged assets into `(logical_path, disk_file)` pairs
/// for [`DevServer::serve_files`], writing any generated bytes (such as pruned
/// `assets.toml`) under `scratch_dir`.
pub(crate) fn materialize_dev_assets(
    assets: &[build::PackagedAsset],
    scratch_dir: &Path,
) -> anyhow::Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::with_capacity(assets.len());
    for asset in assets {
        match &asset.content {
            build::PackagedAssetContent::File(source) => {
                out.push((asset.path.clone(), source.clone()));
            }
            build::PackagedAssetContent::Bytes(bytes) => {
                let dest = scratch_dir.join(&asset.path);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dest, bytes)
                    .with_context(|| format!("write pruned {}", asset.path))?;
                out.push((asset.path.clone(), dest));
            }
        }
    }
    Ok(out)
}

/// The hosts connected to the dev server: what they do is shown as `•`
/// lines, their log lines with their names.
#[derive(Default)]
struct Devices {
    connected: Mutex<Vec<String>>,
    /// The session ends.
    closing: AtomicBool,
    /// A host asked to start the session again with the app's Rust code
    /// built anew ([`ClientEvent::Reload`]).
    reload: AtomicBool,
    /// The step that waits for the first host ([`DevSession::until_connected`]).
    starting: Mutex<Option<ui::Step>>,
}

impl Devices {
    fn connected(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.connected.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn starting(&self) -> std::sync::MutexGuard<'_, Option<ui::Step>> {
        self.starting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn on_event(&self, event: ClientEvent) {
        match event {
            ClientEvent::Connected { device, build } => {
                self.starting().take();
                let build = build.map_or(String::new(), |b| format!(", build {b}"));
                ui::event(format!("{device} connected{build}"));
                let mut connected = self.connected();
                connected.push(device.clone());
                let count = connected.len();
                drop(connected);
                crate::dev_rpc::emit_client("connected", &device, count);
            }
            ClientEvent::CannotRun {
                device,
                missing,
                install,
            } => {
                let label = short_name(&self.connected(), &device);
                let install =
                    install.map_or(String::new(), |c| format!(": {c} installs this app's host"));
                ui::warn(format!(
                    "{label}: its host has no {} (it was built for another app){install}",
                    missing.join(", ")
                ));
            }
            ClientEvent::Disconnected { device } => {
                let count = {
                    let mut connected = self.connected();
                    if let Some(i) = connected.iter().position(|d| *d == device) {
                        connected.remove(i);
                    }
                    connected.len()
                };
                if !self.closing.load(Ordering::Relaxed) {
                    ui::event(ui::dim(format!("{device} disconnected")));
                    crate::dev_rpc::emit_client("disconnected", &device, count);
                }
            }
            ClientEvent::Log(log) => {
                let (label, several) = {
                    let connected = self.connected();
                    (short_name(&connected, &log.device), connected.len() > 1)
                };
                let device = logger::Device {
                    name: &log.device,
                    label: &label,
                    several,
                };
                logger::device(&device, log.level, &log.target, &log.message);
            }
            ClientEvent::Reload { device } => {
                let label = short_name(&self.connected(), &device);
                ui::event(format!("{label} reloads the app"));
                self.reload.store(true, Ordering::Relaxed);
            }
            // Only a test session's traced app sends its batches.
            ClientEvent::Trace { .. } => {}
        }
    }
}

/// `device` without its model ("iOS Simulator (iPhone 16 Plus)": "iOS
/// Simulator"), unless another connected device has that name too.
fn short_name(connected: &[String], device: &str) -> String {
    let short = |name: &str| name.split_once(" (").map_or(name, |(s, _)| s).to_owned();
    let name = short(device);
    let shared = connected
        .iter()
        .any(|other| other != device && short(other) == name);
    if shared { device.to_owned() } else { name }
}

/// The commands that install the app in `dir`'s host, for the platforms
/// `nsh run` has a target for.
fn install_commands(dir: &Path) -> Vec<(HostPlatform, String)> {
    let app = match ui::path(dir) {
        dot if dot == "." => String::new(),
        path if path.contains(' ') => format!(" '{path}'"),
        path => format!(" {path}"),
    };
    use crate::run::Target;
    // The target this machine's `nsh run` defaults to goes without a flag.
    let run = |target: Target, name: &str| {
        if target == Target::native() {
            format!("nsh run{app}")
        } else {
            format!("nsh run{app} --target {name}")
        }
    };
    vec![
        (HostPlatform::MacCatalyst, run(Target::Catalyst, "catalyst")),
        (HostPlatform::MacOs, run(Target::Macos, "macos")),
        (HostPlatform::Linux, run(Target::Linux, "linux")),
        (HostPlatform::Windows, run(Target::Windows, "windows")),
        (HostPlatform::Gpui, run(Target::Gpui, "gpui")),
        (HostPlatform::Tui, run(Target::Tui, "tui")),
        (HostPlatform::IosSimulator, run(Target::Ios, "ios")),
        (HostPlatform::Android, run(Target::Android, "android")),
        (HostPlatform::Tizen, run(Target::Tizen, "tizen")),
        (HostPlatform::Web, run(Target::Web, "web")),
    ]
}

fn start_server(
    listen: Listen,
    assets_root: &Path,
    devices: Arc<Devices>,
) -> anyhow::Result<DevServer> {
    let Listen { port, host } = listen;
    if ui::stop_requested() {
        anyhow::bail!("development session is stopping");
    }
    let addr = SocketAddr::from((host, port));
    DevServer::start(
        addr,
        nsh_js::BYTECODE_VERSION,
        Some(assets_root.to_path_buf()),
        move |event| devices.on_event(event),
    )
    .map_err(|error| {
        let message = if error.kind() == std::io::ErrorKind::AddrInUse {
            format!(
                "start dev server: port {port} is taken; stop what uses it or choose another --port"
            )
        } else {
            format!("start dev server on port {port}")
        };
        anyhow::Error::new(error).context(message)
    })
}

enum DebounceOutcome {
    RustChanged,
    Ready(Vec<PathBuf>),
}

/// Drains filesystem events until `deadline`, collecting changed source paths
/// and aborting immediately if a Rust file changed. If a direct notification
/// arrives during debounce, it is queued into `pending` and ends the wait early.
fn drain_debounce(
    rx: &mpsc::Receiver<WatchMsg>,
    deadline: Instant,
    is_rust: impl Fn(&Path) -> bool,
    pending: &mut VecDeque<WatchMsg>,
) -> DebounceOutcome {
    let mut paths = Vec::new();
    while let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match msg {
            WatchMsg::Fs(event) => {
                if !matches!(event.kind, notify::EventKind::Access(_)) {
                    if event.paths.iter().any(|p| is_rust(p)) {
                        return DebounceOutcome::RustChanged;
                    }
                    paths.extend(event.paths);
                }
            }
            WatchMsg::Direct(files) => {
                pending.push_back(WatchMsg::Direct(files));
                break;
            }
            WatchMsg::RpcRebuild => {
                pending.push_back(WatchMsg::RpcRebuild);
                break;
            }
            WatchMsg::RpcShutdown => {
                pending.push_back(WatchMsg::RpcShutdown);
                break;
            }
        }
    }
    DebounceOutcome::Ready(paths)
}

/// What a change to the app's Rust code does to a development session.
#[derive(Debug, PartialEq, Eq)]
enum RustChange {
    /// It starts again now.
    Restart,
    /// It keeps running until a host reloads ([`ClientEvent::Reload`]).
    Wait,
}

/// A change to the app's Rust code with `prompting` hosts that ask before
/// reloading: none starts the session again; else `prebuild` builds what
/// the next one runs, then `ready` offers it or `failed` reports its error.
fn rust_change(
    prompting: usize,
    prebuild: impl FnOnce() -> anyhow::Result<()>,
    ready: impl FnOnce(),
    failed: impl FnOnce(anyhow::Error),
) -> RustChange {
    if prompting == 0 {
        return RustChange::Restart;
    }
    match prebuild() {
        Ok(()) => ready(),
        Err(error) => failed(error),
    }
    RustChange::Wait
}

#[cfg(test)]
fn collect_until_deadline(
    rx: &mpsc::Receiver<notify::Event>,
    deadline: Instant,
    is_rust: impl Fn(&Path) -> bool,
    changed_paths: &mut Vec<PathBuf>,
) -> bool {
    while let Ok(event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if !matches!(event.kind, notify::EventKind::Access(_)) {
            if event.paths.iter().any(|p| is_rust(p)) {
                return true;
            }
            changed_paths.extend(event.paths);
        }
    }
    false
}

/// The lock of `globs`, whatever a thread that held it did.
fn lock(
    globs: &Mutex<Vec<nsh_bundler::GlobDir>>,
) -> std::sync::MutexGuard<'_, Vec<nsh_bundler::GlobDir>> {
    globs.lock().unwrap_or_else(|e| e.into_inner())
}

/// A watcher of the directories outside the app that `import.meta.glob`
/// patterns search ([`watch_globs`]): it sends `tx` the events of the
/// files `globs` match, in directories new too, and none of the rest of
/// what it watches (a library's other files, its `target` or
/// `node_modules`, which the patterns' search skips unless they name them).
fn glob_watcher(
    globs: Arc<Mutex<Vec<nsh_bundler::GlobDir>>>,
    tx: mpsc::Sender<WatchMsg>,
) -> notify::Result<notify::RecommendedWatcher> {
    notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event {
            let globs = lock(&globs);
            if event
                .paths
                .iter()
                .any(|p| globs.iter().any(|g| g.matches(p)))
            {
                let _ = tx.send(WatchMsg::Fs(event));
                return;
            }
            // A directory made under a glob's: inotify watches it only
            // once it reports it, so the files already written in it come
            // without events of their own. They are looked for here.
            if matches!(event.kind, notify::EventKind::Create(_)) {
                let mut found = Vec::new();
                for path in &event.paths {
                    if path.is_dir() && globs.iter().any(|g| path.starts_with(&g.dir)) {
                        globbed_files(path, &globs, &mut found);
                    }
                }
                if !found.is_empty() {
                    let mut files = notify::Event::new(notify::EventKind::Create(
                        notify::event::CreateKind::File,
                    ));
                    files.paths = found;
                    let _ = tx.send(WatchMsg::Fs(files));
                }
            }
        }
    })
}

/// The files below `dir` that `globs` match, into `found`. The directories
/// the globs' search skips (`node_modules`, `target`, a dot directory) are
/// not entered unless a pattern names them.
fn globbed_files(dir: &Path, globs: &[nsh_bundler::GlobDir], found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let skipped = name.starts_with('.')
                || name == "node_modules"
                || name == "target"
                || name == "artifacts-temp"
                || name == "dist";
            if !skipped || globs.iter().any(|g| g.pattern.contains(name.as_str())) {
                globbed_files(&path, globs, found);
            }
        } else if globs.iter().any(|g| g.matches(&path)) {
            found.push(path);
        }
    }
}

/// Watches, recursively, the directories of `globs` not `watched` yet. One
/// that cannot be watched is reported and tried again after the next build.
fn watch_globs(
    watcher: &mut impl Watcher,
    globs: &Mutex<Vec<nsh_bundler::GlobDir>>,
    watched: &mut HashSet<PathBuf>,
) {
    let dirs: Vec<PathBuf> = lock(globs).iter().map(|g| g.dir.clone()).collect();
    for dir in dirs {
        if watched.contains(&dir) {
            continue;
        }
        match watcher.watch(&dir, RecursiveMode::Recursive) {
            Ok(()) => {
                ui::debug(format!("watching {} for import.meta.glob", ui::path(&dir)));
                watched.insert(dir);
            }
            Err(err) => ui::warn(format!(
                "cannot watch {} for import.meta.glob: {err}",
                ui::path(&dir)
            )),
        }
    }
}

/// Directory components whose build/cache/VCS/scratch contents must never
/// wake filesystem watchers or enqueue [`WatchMsg`] items.
pub(crate) const IGNORED_WATCH_COMPONENTS: [&str; 6] = [
    "target",
    ".nsh",
    "node_modules",
    ".git",
    "artifacts-temp",
    "dist",
];

/// Whether `name` matches one of [`IGNORED_WATCH_COMPONENTS`].
pub(crate) fn is_ignored_watch_component(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| IGNORED_WATCH_COMPONENTS.contains(&s))
}

/// Pre-filter executed inside `notify::RecommendedWatcher` callbacks so writes
/// under `target/`, `.nsh/`, `node_modules/`, `.git/`, `artifacts-temp/`,
/// `dist/`, or configured `watch.ignore` paths are dropped before allocating
/// or sending on the `mpsc` channel.
pub(crate) struct WatchFilter {
    roots: Vec<PathBuf>,
    ignored_dirs: Vec<PathBuf>,
}

impl WatchFilter {
    pub(crate) fn new(
        roots: impl IntoIterator<Item = PathBuf>,
        ignored_dirs: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut filter = Self {
            roots: Vec::new(),
            ignored_dirs: Vec::new(),
        };
        for root in roots {
            filter.add_root(&root);
        }
        for dir in ignored_dirs {
            Self::push_variants(&mut filter.ignored_dirs, &dir);
        }
        filter
    }

    pub(crate) fn add_root(&mut self, root: &Path) {
        Self::push_variants(&mut self.roots, root);
        // Longest root first so nested roots strip against the deepest match.
        self.roots
            .sort_by_key(|b| std::cmp::Reverse(b.as_os_str().len()));
    }

    fn push_variants(out: &mut Vec<PathBuf>, path: &Path) {
        let push_unique = |vec: &mut Vec<PathBuf>, candidate: PathBuf| {
            if !vec.contains(&candidate) {
                vec.push(candidate);
            }
        };
        push_unique(out, path.to_path_buf());
        if let Ok(canon) = dunce::canonicalize(path) {
            push_unique(out, canon);
        }
        if let Ok(std_canon) = std::fs::canonicalize(path) {
            push_unique(out, std_canon);
        }
    }

    pub(crate) fn is_ignored_path(&self, path: &Path) -> bool {
        if self.ignored_dirs.iter().any(|dir| path.starts_with(dir)) {
            return true;
        }
        for root in &self.roots {
            if let Ok(rest) = path.strip_prefix(root) {
                return rest
                    .components()
                    .any(|c| is_ignored_watch_component(c.as_os_str()));
            }
        }
        path.components()
            .any(|c| is_ignored_watch_component(c.as_os_str()))
    }

    pub(crate) fn should_keep_event(&self, event: &mut notify::Event) -> bool {
        if matches!(event.kind, notify::EventKind::Access(_)) {
            return false;
        }
        event.paths.retain(|p| !self.is_ignored_path(p));
        !event.paths.is_empty()
    }
}

/// Watches project roots with `NonRecursive` on the root itself plus
/// `Recursive` on each non-ignored top-level subdirectory, avoiding kernel
/// recursive watches over `target/`, `.nsh/`, `node_modules/`, `.git/`,
/// `artifacts-temp/`, and `dist/` while dynamically attaching new top-level
/// source folders created during the session.
pub(crate) struct SelectiveRoots {
    roots: Vec<(PathBuf, Vec<PathBuf>)>,
    watched_subdirs: HashSet<PathBuf>,
    watch_ignored: Vec<PathBuf>,
}

impl SelectiveRoots {
    pub(crate) fn new(watch_ignored: Vec<PathBuf>) -> Self {
        Self {
            roots: Vec::new(),
            watched_subdirs: HashSet::new(),
            watch_ignored,
        }
    }

    pub(crate) fn watch_root(
        &mut self,
        watcher: &mut impl Watcher,
        root: &Path,
    ) -> anyhow::Result<()> {
        watcher
            .watch(root, RecursiveMode::NonRecursive)
            .with_context(|| format!("watch {}", root.display()))?;
        let mut aliases = Vec::new();
        WatchFilter::push_variants(&mut aliases, root);
        self.roots.push((root.to_path_buf(), aliases));

        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let path = entry.path();
                if self.should_skip_subdir(&entry.file_name(), &path) {
                    continue;
                }
                self.attach_subdir(watcher, &path)?;
            }
        }
        Ok(())
    }

    fn should_skip_subdir(&self, name: &std::ffi::OsStr, path: &Path) -> bool {
        is_ignored_watch_component(name)
            || self.watch_ignored.iter().any(|ig| path.starts_with(ig))
            || path.join(".git").exists()
    }

    fn mark_subdir_watched(&mut self, path: &Path) {
        self.watched_subdirs.insert(path.to_path_buf());
        if let Ok(canon) = dunce::canonicalize(path) {
            self.watched_subdirs.insert(canon);
        }
        if let Ok(std_canon) = std::fs::canonicalize(path) {
            self.watched_subdirs.insert(std_canon);
        }
    }

    fn attach_subdir(&mut self, watcher: &mut impl Watcher, path: &Path) -> anyhow::Result<()> {
        if self.watched_subdirs.contains(path) {
            return Ok(());
        }
        watcher
            .watch(path, RecursiveMode::Recursive)
            .with_context(|| format!("watch {}", path.display()))?;
        self.mark_subdir_watched(path);
        Ok(())
    }

    /// Attaches recursive watches to any newly created non-ignored top-level
    /// subdirectories referenced by `paths`, returning existing files inside
    /// those new subdirectories so simultaneous `mkdir -p` + file writes are
    /// never missed.
    pub(crate) fn absorb_new_subdirs(
        &mut self,
        watcher: &mut impl Watcher,
        paths: &[PathBuf],
    ) -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        for path in paths {
            for (root, aliases) in &self.roots {
                for alias in aliases {
                    let Ok(rest) = path.strip_prefix(alias) else {
                        continue;
                    };
                    let Some(std::path::Component::Normal(first)) = rest.components().next() else {
                        continue;
                    };
                    let subdir = root.join(first);
                    if !self.watched_subdirs.contains(&subdir)
                        && !self.should_skip_subdir(first, &subdir)
                        && subdir.is_dir()
                        && !candidates.contains(&subdir)
                    {
                        candidates.push(subdir);
                    }
                    break;
                }
            }
        }
        let mut discovered = Vec::new();
        for subdir in candidates {
            if watcher.watch(&subdir, RecursiveMode::Recursive).is_ok() {
                self.mark_subdir_watched(&subdir);
                self.collect_existing_files(&subdir, &mut discovered);
            }
        }
        discovered
    }

    fn collect_existing_files(&self, dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if !self.should_skip_subdir(&entry.file_name(), &path) {
                    self.collect_existing_files(&path, out);
                }
            } else {
                out.push(path);
            }
        }
    }
}

fn has_ignored_component_below(root: &Path, path: &Path) -> bool {
    if let Ok(rest) = path.strip_prefix(root) {
        return rest
            .components()
            .any(|c| is_ignored_watch_component(c.as_os_str()));
    }
    if let Ok(canon_path) = dunce::canonicalize(path) {
        let canon_root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if let Ok(rest) = canon_path.strip_prefix(&canon_root) {
            return rest
                .components()
                .any(|c| is_ignored_watch_component(c.as_os_str()));
        }
    }
    false
}

#[cfg(test)]
fn rust_changed_until(
    rx: &mpsc::Receiver<notify::Event>,
    deadline: Instant,
    is_rust: impl Fn(&Path) -> bool,
) -> bool {
    let mut ignored = Vec::new();
    collect_until_deadline(rx, deadline, is_rust, &mut ignored)
}

/// Match canonical watcher paths even when an ignored directory does not
/// exist yet or an event reports a file that was deleted or renamed.
fn normalize_watch_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = dunce::canonicalize(path) {
        return canonical;
    }
    let mut missing = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        missing.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if !parent.as_os_str().is_empty()
            && let Ok(mut canonical) = dunce::canonicalize(parent)
        {
            for part in missing.iter().rev() {
                canonical.push(part);
            }
            return canonical;
        }
        cur = parent;
    }
    path.to_path_buf()
}

fn is_excluded_path(path: &Path, src_dir: &Path, app_dir: &Path, ignored: &[PathBuf]) -> bool {
    // Inside the app, the generated `.nsh` and installed `node_modules` are
    // not its sources. The directories the app itself lives in are not
    // judged: an app kept below one of that name still rebuilds. Only what
    // follows the prefix `path` shares with the app directory is judged, so
    // `../shared` next to the app counts as source, while `node_modules/pkg`
    // of a project above the app stays excluded.
    let shared = path
        .components()
        .zip(app_dir.components())
        .take_while(|(a, b)| a == b)
        .count();
    path.components()
        .skip(shared)
        .any(|c| c.as_os_str() == ".nsh" || c.as_os_str() == "node_modules")
        || has_ignored_component_below(src_dir, path)
        || in_nested_checkout(src_dir, path)
        || ignored.iter().any(|dir| path.starts_with(dir))
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            extensions
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
}

fn is_source_extension(path: &Path) -> bool {
    has_extension(
        path,
        &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "json"],
    )
}

fn is_asset_extension(path: &Path) -> bool {
    // Images, audio, video, and fonts imported by `nsh-bundler`.
    has_extension(
        path,
        &[
            "png", "jpg", "jpeg", "gif", "webp", "heic", "svg", "wav", "m4a", "aac", "mp3", "mp4",
            "mov", "m4v", "webm", "ttf", "otf", "woff", "woff2",
        ],
    )
}

fn is_locale_path(path: &Path, app_dir: &Path) -> bool {
    path.starts_with(app_dir.join(nsh_i18n::LOCALES_DIR))
        && matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yml" | "yaml" | "json" | "toml")
        )
}

fn is_app_config(path: &Path, src_dir: &Path, app_dir: &Path) -> bool {
    path == app_dir.join("nsh.json")
        || path == src_dir.join("nsh.json")
        || path == app_dir.join("nsh.lock")
}

/// Decides whether `raw` should trigger a JS/TSX rebuild.
///
/// After a successful build (`!build_failed && !watch_files.is_empty()`), only
/// exact recorded bundler inputs, app configuration files, `locales/` files,
/// and files matching the build's `import.meta.glob` patterns rebuild so
/// unimported scripts, design data, or test fixtures in the same directory do
/// not reload the app. After a build error, matching keeps the previously
/// recorded bundler inputs and widens to any non-ignored source or asset
/// extension so fixing a watched file or creating a missing import recovers
/// automatically.
fn should_rebuild_path(
    raw: &Path,
    src_dir: &Path,
    app_dir: &Path,
    ignored: &[PathBuf],
    watch_files: &HashSet<PathBuf>,
    glob_patterns: &[nsh_bundler::GlobDir],
    build_failed: bool,
) -> bool {
    let path = normalize_watch_path(raw);
    if is_excluded_path(raw, src_dir, app_dir, ignored)
        || is_excluded_path(&path, src_dir, app_dir, ignored)
    {
        return false;
    }
    if is_app_config(&path, src_dir, app_dir)
        || is_app_config(raw, src_dir, app_dir)
        || is_locale_path(&path, app_dir)
        || is_locale_path(raw, app_dir)
    {
        return true;
    }
    if !build_failed && !watch_files.is_empty() {
        watch_files.contains(&path)
            || watch_files.contains(raw)
            || glob_patterns
                .iter()
                .any(|glob| glob.matches(&path) || glob.matches(raw))
    } else {
        watch_files.contains(&path)
            || watch_files.contains(raw)
            || is_source_extension(&path)
            || is_asset_extension(&path)
    }
}

/// Decides whether `event` should trigger a JS/TSX rebuild.
#[cfg(test)]
fn should_rebuild(
    event: &notify::Event,
    src_dir: &Path,
    app_dir: &Path,
    ignored: &[PathBuf],
    watch_files: &HashSet<PathBuf>,
    glob_patterns: &[nsh_bundler::GlobDir],
    build_failed: bool,
) -> bool {
    event.paths.iter().any(|raw| {
        should_rebuild_path(
            raw,
            src_dir,
            app_dir,
            ignored,
            watch_files,
            glob_patterns,
            build_failed,
        )
    })
}

/// The absolute directories `ignore` names (`nsh.json`'s `"watch.ignore"`):
/// resolve relative entries against `dir` so `../shared` matches the
/// canonical paths of imported modules and local Rust dependencies.
pub(crate) fn ignored_dirs(ignore: &[String], dir: &Path) -> Vec<PathBuf> {
    ignore
        .iter()
        .map(|entry| {
            let path = Path::new(entry);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                normalize_watch_path(&dir.join(path))
            }
        })
        .collect()
}

/// Whether `path` is in another Git checkout kept below `root` (a
/// `git worktree` or a clone in `.worktrees/`): a directory between them
/// holds its own `.git`. Its edits are not the app's.
pub(crate) fn in_nested_checkout(root: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    let mut dir = root.to_path_buf();
    let mut parts = rest.components().peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        dir.push(part);
        if dir.join(".git").exists() {
            return true;
        }
    }
    false
}

/// Private IPv4 addresses of physical network interfaces (`en*`; on Linux
/// also `eth*` and Wi-Fi's `wl*`), where devices on the same Wi-Fi or
/// Ethernet can reach this machine. VPN and proxy tunnels are skipped.
#[cfg(unix)]
pub(crate) fn lan_ips() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a linked list that we walk read-only and free
    // with freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return ips;
        }
        let mut cur = list;
        while let Some(ifa) = cur.as_ref() {
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || i32::from((*ifa.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            if !["en", "eth", "wl"].iter().any(|p| name.starts_with(p)) {
                continue;
            }
            let addr = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
            if ip.is_private() && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        libc::freeifaddrs(list);
    }
    ips
}

/// Private IPv4 addresses of the Ethernet and Wi-Fi adapters that are up
/// (by Windows' interface types: VPN, Hyper-V and WSL adapters are of
/// other types).
#[cfg(windows)]
pub(crate) fn lan_ips() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::{
        Foundation::ERROR_BUFFER_OVERFLOW,
        NetworkManagement::{
            IpHelper::{
                GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
                GetAdaptersAddresses, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
                IP_ADAPTER_ADDRESSES_LH,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::{AF_INET, SOCKADDR_IN},
    };

    let mut ips = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    // u64s keep the structures written into the buffer aligned.
    let mut buffer: Vec<u64> = vec![0; 2048];
    loop {
        let mut size = (buffer.len() * 8) as u32;
        // SAFETY: the buffer holds `size` writable bytes.
        let result = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if result == ERROR_BUFFER_OVERFLOW {
            buffer = vec![0; (size as usize).div_ceil(8)];
            continue;
        }
        if result != 0 {
            return ips;
        }
        break;
    }
    let mut adapter = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: the call filled the buffer with a linked list of adapters and
    // their addresses, all inside it, walked read-only while it lives.
    unsafe {
        while let Some(a) = adapter.as_ref() {
            adapter = a.Next;
            if a.OperStatus != IfOperStatusUp
                || !matches!(a.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
            {
                continue;
            }
            let mut unicast = a.FirstUnicastAddress;
            while let Some(u) = unicast.as_ref() {
                unicast = u.Next;
                let addr = u.Address.lpSockaddr;
                if addr.is_null() || (*addr).sa_family != AF_INET {
                    continue;
                }
                let addr = &*(addr as *const SOCKADDR_IN);
                let ip = Ipv4Addr::from(u32::from_be(addr.sin_addr.S_un.S_addr));
                if ip.is_private() && !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
    }
    ips
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::Listen;

    fn on_network(port: u16) -> Listen {
        Listen::new(port, true)
    }

    #[test]
    fn only_a_network_listen_is_open_to_other_machines() {
        let dir = std::env::temp_dir();
        let local = Listen::new(0, false);
        let server = super::start_server(local, &dir, Default::default()).unwrap();
        assert!(server.local_addr().ip().is_loopback());
        let server = super::start_server(on_network(0), &dir, Default::default()).unwrap();
        assert!(server.local_addr().ip().is_unspecified());
    }

    #[test]
    fn explicit_host_is_the_bound_address() {
        let listen = Listen {
            port: 0,
            host: Ipv4Addr::LOCALHOST,
        };
        let server =
            super::start_server(listen, &std::env::temp_dir(), Default::default()).unwrap();
        assert_eq!(server.local_addr().ip(), listen.host);
    }

    #[test]
    fn loopback_url_targets_127_0_0_1_even_when_bound_to_all_interfaces() {
        let dir = std::env::temp_dir().join(format!("nsh-loopback-url-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("App.tsx");
        std::fs::write(&entry, "export default function App() { return null; }\n").unwrap();
        let session = super::DevSession::start(&entry, on_network(0), false, None, None).unwrap();
        let expected = format!("ws://127.0.0.1:{}{}", session.port(), super::WS_PATH);
        assert_eq!(session.loopback_url(), expected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_json_syntax_starts_a_session_but_unreadable_config_does_not() {
        let dir = std::env::temp_dir().join(format!("nsh-dev-bad-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("App.tsx");
        std::fs::write(
            &entry,
            "import { mount, Text } from 'nsh'; mount(() => <Text />);\n",
        )
        .unwrap();
        std::fs::write(dir.join("nsh.json"), "{ broken").unwrap();
        let session = super::DevSession::start(&entry, on_network(0), false, None, None).unwrap();
        assert!(session.build_failed.get());
        drop(session);

        std::fs::write(dir.join("nsh.json"), b"{ \"name\": \"Caf\xe9\" }").unwrap();
        let error = super::DevSession::start(&entry, on_network(0), false, None, None)
            .err()
            .expect("an unreadable config fails");
        assert!(format!("{error:#}").contains("nsh.json"), "{error:#}");
        std::fs::remove_file(dir.join("nsh.json")).unwrap();
        std::fs::create_dir(dir.join("nsh.json")).unwrap();
        let error = super::DevSession::start(&entry, on_network(0), false, None, None)
            .err()
            .expect("an unreadable config fails");
        assert!(format!("{error:#}").contains("nsh.json"), "{error:#}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn occupied_port_fails_without_moving_or_stopping_the_listener() {
        let taken = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = taken.local_addr().unwrap().port();
        let error =
            super::start_server(on_network(port), &std::env::temp_dir(), Default::default())
                .err()
                .expect("must not move to another port");
        assert!(error.to_string().contains(&format!("port {port}")));
        assert_eq!(
            error
                .root_cause()
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .kind(),
            std::io::ErrorKind::AddrInUse
        );
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    }

    #[test]
    fn zero_allocates_a_port_and_an_explicit_port_is_kept() {
        let dir = std::env::temp_dir();
        let server = super::start_server(on_network(0), &dir, Default::default()).unwrap();
        let port = server.local_addr().port();
        assert_ne!(port, 0);
        drop(server);
        let server = super::start_server(on_network(port), &dir, Default::default()).unwrap();
        assert_eq!(server.local_addr().port(), port);
    }

    #[test]
    fn devices_go_by_short_names_unless_two_share_one() {
        let connected = [
            "iOS Simulator (iPhone 16 Plus)".to_owned(),
            "Mac Catalyst".to_owned(),
        ];
        assert_eq!(
            super::short_name(&connected, &connected[0]),
            "iOS Simulator"
        );
        assert_eq!(
            super::short_name(&connected, "Mac Catalyst"),
            "Mac Catalyst"
        );
        let two = [
            "iOS Simulator (iPhone 16 Plus)".to_owned(),
            "iOS Simulator (iPad Air)".to_owned(),
        ];
        assert_eq!(super::short_name(&two, &two[1]), "iOS Simulator (iPad Air)");
    }

    /// A file a glob outside the app matches, added in a directory that is
    /// new, reaches the session; what the glob's search skips does not.
    #[test]
    fn glob_watch_sees_a_file_added_in_a_new_directory_outside_the_app() {
        use std::{
            collections::HashSet,
            path::Path,
            sync::{Arc, Mutex},
            time::{Duration, Instant},
        };

        let top = std::env::temp_dir().join(format!("nsh-glob-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        let write = |path: &Path, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(&top.join("lib/src/A.preview.tsx"), "export const a = 1;\n");
        write(
            &top.join("app/App.tsx"),
            "import { mount, Text } from \"nsh\";\n\
             const all = import.meta.glob(\"/../lib/**/*.preview.tsx\");\n\
             mount(() => <Text>{Object.keys(all).join()}</Text>);\n",
        );
        let top = dunce::canonicalize(&top).unwrap();
        let hot = nsh_bundler::bundle_hot(&top.join("app/App.tsx"), &[]).unwrap();
        let dirs: Vec<&Path> = hot.glob_dirs.iter().map(|g| g.dir.as_path()).collect();
        assert_eq!(dirs, [top.join("lib")]);

        let globs = Arc::new(Mutex::new(hot.glob_dirs.clone()));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut watcher = super::glob_watcher(globs.clone(), tx).unwrap();
        let mut watched = HashSet::new();
        super::watch_globs(&mut watcher, &globs, &mut watched);
        assert!(watched.contains(&top.join("lib")));
        // The watcher's stream starts.
        std::thread::sleep(Duration::from_millis(300));
        write(&top.join("lib/node_modules/x/C.preview.tsx"), "");
        write(&top.join("lib/src/new/D.tsx"), "");
        let added = top.join("lib/src/new/deeper/B.preview.tsx");
        write(&added, "export const b = 1;\n");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = false;
        while let Ok(event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            assert!(
                !event
                    .paths()
                    .iter()
                    .all(|p| p.ends_with("C.preview.tsx") || p.ends_with("D.tsx")),
                "{event:?}"
            );
            if event.paths().contains(&added) {
                seen = true;
                break;
            }
        }
        assert!(seen, "no event for {}", added.display());
        drop(watcher);
        let _ = std::fs::remove_dir_all(top);
    }

    #[test]
    fn a_rust_change_right_after_a_tsx_change_is_not_lost() {
        use std::{path::Path, time::Instant};

        use notify::{
            Event, EventKind,
            event::{AccessKind, DataChange, ModifyKind},
        };

        let saved = |path: &str| {
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                .add_path(path.into())
        };
        let is_rust = |path: &Path| path.extension().is_some_and(|e| e == "rs");
        let (tx, rx) = std::sync::mpsc::channel();
        // `App.tsx`, then `src/lib.rs` within the debounce (a checkout, a
        // formatter): the session starts again.
        tx.send(saved("/app/App.tsx")).unwrap();
        tx.send(saved("/app/src/lib.rs")).unwrap();
        let deadline = Instant::now() + super::DEBOUNCE;
        assert!(super::rust_changed_until(&rx, deadline, is_rust));
        // A read of the Rust code (inotify reports a build's own) is no
        // change: only the TSX is built again.
        tx.send(saved("/app/App.tsx")).unwrap();
        tx.send(Event::new(EventKind::Access(AccessKind::Read)).add_path("/app/src/lib.rs".into()))
            .unwrap();
        let deadline = Instant::now() + super::DEBOUNCE;
        assert!(!super::rust_changed_until(&rx, deadline, is_rust));
    }

    #[test]
    fn edits_in_a_checkout_kept_in_the_app_do_not_rebuild_it() {
        use notify::{
            Event, EventKind,
            event::{DataChange, ModifyKind},
        };

        let dir = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("nsh-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join(".worktrees/feature");
        std::fs::create_dir_all(nested.join("src")).unwrap();
        std::fs::write(nested.join(".git"), "gitdir: elsewhere\n").unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let saved = |path: std::path::PathBuf| {
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
        };
        let no_ignored: Vec<std::path::PathBuf> = Vec::new();
        let no_watch_files = std::collections::HashSet::new();
        assert!(super::should_rebuild(
            &saved(dir.join("App.tsx")),
            &dir,
            &dir,
            &no_ignored,
            &no_watch_files,
            &[],
            false,
        ));
        assert!(super::should_rebuild(
            &saved(dir.join("src/view.tsx")),
            &dir,
            &dir,
            &no_ignored,
            &no_watch_files,
            &[],
            false,
        ));
        assert!(!super::should_rebuild(
            &saved(nested.join("App.tsx")),
            &dir,
            &dir,
            &no_ignored,
            &no_watch_files,
            &[],
            false,
        ));
        assert!(!super::should_rebuild(
            &saved(nested.join("src/view.tsx")),
            &dir,
            &dir,
            &no_ignored,
            &no_watch_files,
            &[],
            false,
        ));
        // The app's own `.git` is not a checkout below it.
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        assert!(super::should_rebuild(
            &saved(dir.join("App.tsx")),
            &dir,
            &dir,
            &no_ignored,
            &no_watch_files,
            &[],
            false,
        ));
        // What `watch.ignore` names is skipped, however it is spelled.
        let ignored = super::ignored_dirs(
            &[
                "vendor".into(),
                "third/jpeg".into(),
                nested.to_string_lossy().into(),
            ],
            &dir,
        );
        assert_eq!(
            ignored,
            vec![
                dir.join("vendor"),
                dir.join("third/jpeg"),
                dir.join(".worktrees/feature")
            ]
        );
        assert!(!super::should_rebuild(
            &saved(dir.join("vendor/lib.ts")),
            &dir,
            &dir,
            &ignored,
            &no_watch_files,
            &[],
            false,
        ));
        assert!(!super::should_rebuild(
            &saved(dir.join("third/jpeg/turbo.ts")),
            &dir,
            &dir,
            &ignored,
            &no_watch_files,
            &[],
            false,
        ));
        assert!(super::should_rebuild(
            &saved(dir.join("third/png.ts")),
            &dir,
            &dir,
            &ignored,
            &no_watch_files,
            &[],
            false,
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Removes its directory when dropped, so a failing assertion leaves
    /// nothing behind.
    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn watch_ignore_resolves_siblings_of_the_app() {
        let root = TempDir(
            std::env::temp_dir().join(format!("nsh-ignore-sibling-{}", std::process::id())),
        );
        std::fs::create_dir_all(root.0.join("app")).unwrap();
        std::fs::create_dir_all(root.0.join("shared")).unwrap();
        let root_dir = dunce::canonicalize(&root.0).unwrap();
        let app = root_dir.join("app");
        let ignored = super::ignored_dirs(&["../shared".into(), "../generated/types".into()], &app);

        assert_eq!(
            ignored,
            [root_dir.join("shared"), root_dir.join("generated/types")]
        );
    }

    /// Only `.nsh` and `node_modules` inside the app are left out, not those
    /// in the path of the directory the app is kept in, with the entry in
    /// the app directory or in a subdirectory of it (`"entry"`).
    #[test]
    fn an_app_below_a_nsh_or_node_modules_directory_still_rebuilds() {
        use notify::{
            Event, EventKind,
            event::{DataChange, ModifyKind},
        };

        let saved = |path: std::path::PathBuf| {
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
        };
        let no_ignored: Vec<std::path::PathBuf> = Vec::new();
        let no_watch_files = std::collections::HashSet::new();
        for kept_in in [".nsh", "node_modules"] {
            for entry_dir in ["", "app"] {
                let kept = TempDir(std::env::temp_dir().join(format!(
                    "nsh-kept-below-{}-{}-{}",
                    std::process::id(),
                    kept_in.trim_start_matches('.'),
                    if entry_dir.is_empty() {
                        "root"
                    } else {
                        entry_dir
                    }
                )));
                let app = kept.0.join(kept_in).join("proj");
                std::fs::create_dir_all(app.join(entry_dir)).unwrap();
                std::fs::create_dir_all(kept.0.join(kept_in).join("shared")).unwrap();
                let app = dunce::canonicalize(&app).unwrap();
                let src = app.join(entry_dir);
                let shared = app.parent().unwrap().join("shared");
                let rebuilds = |path: std::path::PathBuf| {
                    super::should_rebuild(
                        &saved(path),
                        &src,
                        &app,
                        &no_ignored,
                        &no_watch_files,
                        &[],
                        false,
                    )
                };
                let case = format!("{kept_in} entry_dir={entry_dir:?}");
                assert!(rebuilds(src.join("App.tsx")), "{case}");
                assert!(rebuilds(app.join("lib/x.ts")), "{case}");
                assert!(rebuilds(app.join("nsh.json")), "{case}");
                assert!(rebuilds(shared.join("util.ts")), "{case}");
                assert!(!rebuilds(app.join(".nsh/types/index.ts")), "{case}");
                assert!(!rebuilds(app.join("node_modules/pkg/index.js")), "{case}");
            }
        }
    }

    #[test]
    fn watcher_filters_unimported_files_and_recovers_after_failed_builds() {
        use std::collections::HashSet;

        use notify::{
            Event, EventKind,
            event::{CreateKind, DataChange, ModifyKind, RemoveKind},
        };

        let raw_root =
            std::env::temp_dir().join(format!("nsh-watch-filter-inputs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw_root);
        let raw_app = raw_root.join("app");
        let raw_sub = raw_app.join("nested");
        let raw_shared = raw_root.join("shared");
        std::fs::create_dir_all(&raw_sub).unwrap();
        std::fs::create_dir_all(&raw_shared).unwrap();
        std::fs::create_dir_all(raw_app.join("locales")).unwrap();
        std::fs::create_dir_all(raw_app.join("tests/fixture")).unwrap();
        std::fs::write(raw_app.join("App.tsx"), "export {};\n").unwrap();
        std::fs::write(raw_sub.join("dep.ts"), "export const dep = 1;\n").unwrap();
        std::fs::write(raw_shared.join("used.ts"), "export const used = 1;\n").unwrap();
        std::fs::write(raw_shared.join("unused.ts"), "export const unused = 1;\n").unwrap();
        std::fs::write(raw_app.join("logo.png"), b"png").unwrap();

        let app_dir = dunce::canonicalize(&raw_app).unwrap();
        let src_dir = app_dir.clone();
        let watch_files: HashSet<std::path::PathBuf> = [
            dunce::canonicalize(raw_app.join("App.tsx")).unwrap(),
            dunce::canonicalize(raw_sub.join("dep.ts")).unwrap(),
            dunce::canonicalize(raw_shared.join("used.ts")).unwrap(),
            dunce::canonicalize(raw_app.join("logo.png")).unwrap(),
        ]
        .into_iter()
        .collect();

        let modified = |path: std::path::PathBuf| {
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
        };
        let created = |path: std::path::PathBuf| {
            Event::new(EventKind::Create(CreateKind::File)).add_path(path)
        };
        let removed = |path: std::path::PathBuf| {
            Event::new(EventKind::Remove(RemoveKind::File)).add_path(path)
        };
        let no_ignored: Vec<std::path::PathBuf> = Vec::new();

        // Unimported scripts, fixtures, and sibling files do not trigger.
        for path in [
            raw_app.join("tests/unused.ts"),
            raw_app.join("scripts/build.ts"),
            raw_app.join("generated/probe.js"),
            raw_app.join("target/info.json"),
            raw_app.join("tests/fixture/nsh.json"),
            raw_shared.join("unused.ts"),
            raw_app.clone(),
        ] {
            assert!(
                !super::should_rebuild(
                    &modified(path.clone()),
                    &src_dir,
                    &app_dir,
                    &no_ignored,
                    &watch_files,
                    &[],
                    false
                ),
                "unexpected rebuild for {}",
                path.display()
            );
        }

        // Imported sources, assets, configs, and new locale files trigger.
        for event in [
            modified(raw_app.join("App.tsx")),
            modified(raw_shared.join("used.ts")),
            modified(raw_app.join("logo.png")),
            created(raw_app.join("nsh.json")),
            created(raw_app.join("locales/fr.yml")),
        ] {
            assert!(
                super::should_rebuild(
                    &event,
                    &src_dir,
                    &app_dir,
                    &no_ignored,
                    &watch_files,
                    &[],
                    false
                ),
                "expected rebuild for {event:?}"
            );
        }
        assert!(!super::should_rebuild(
            &created(raw_app.join("locales/README.md")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            false,
        ));

        // Deleting an imported file (or its parent directory) still matches
        // its canonical entry in `watch_files` even via non-canonical paths.
        std::fs::remove_dir_all(&raw_sub).unwrap();
        assert!(super::should_rebuild(
            &removed(raw_sub.join("dep.ts")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            false,
        ));
        assert!(!super::should_rebuild(
            &removed(raw_app.join("tests/unused.ts")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            false,
        ));

        // After a build failure, newly created source files trigger recovery
        // while ignored paths and non-source files stay skipped.
        assert!(super::should_rebuild(
            &created(raw_app.join("missing-import.ts")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            true,
        ));
        assert!(!super::should_rebuild(
            &created(raw_app.join("README.md")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            true,
        ));
        assert!(!super::should_rebuild(
            &created(raw_app.join(".nsh/types/nsh/index.d.ts")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            true,
        ));

        let _ = std::fs::remove_dir_all(&raw_root);
    }

    #[test]
    fn watcher_recovers_on_watched_files_and_assets_after_failed_builds() {
        use std::collections::HashSet;

        use notify::{
            Event, EventKind,
            event::{CreateKind, DataChange, ModifyKind},
        };

        let raw_root = TempDir(
            std::env::temp_dir().join(format!("nsh-watch-asset-recovery-{}", std::process::id())),
        );
        let raw_app = raw_root.0.join("app");
        std::fs::create_dir_all(raw_app.join("assets")).unwrap();
        std::fs::write(raw_app.join("App.tsx"), "export {};\n").unwrap();
        std::fs::write(raw_app.join("assets/data.bin"), b"raw").unwrap();

        let app_dir = dunce::canonicalize(&raw_app).unwrap();
        let src_dir = app_dir.clone();
        let watch_files: HashSet<std::path::PathBuf> = [
            dunce::canonicalize(raw_app.join("App.tsx")).unwrap(),
            dunce::canonicalize(raw_app.join("assets/data.bin")).unwrap(),
        ]
        .into_iter()
        .collect();
        let no_ignored: Vec<std::path::PathBuf> = Vec::new();

        let modified = |path: std::path::PathBuf| {
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
        };
        let created = |path: std::path::PathBuf| {
            Event::new(EventKind::Create(CreateKind::File)).add_path(path)
        };

        // After a failed build, modifying a previously watched non-source file
        // (such as a `?url` binary import) still triggers recovery.
        assert!(super::should_rebuild(
            &modified(raw_app.join("assets/data.bin")),
            &src_dir,
            &app_dir,
            &no_ignored,
            &watch_files,
            &[],
            true,
        ));

        // After a failed build, creating missing asset files (images, audio,
        // video, fonts, case-insensitively) triggers recovery too.
        for asset in [
            "assets/missing.svg",
            "assets/hero.PNG",
            "assets/tap.wav",
            "assets/clip.mp4",
            "assets/inter.woff2",
        ] {
            assert!(
                super::should_rebuild(
                    &created(raw_app.join(asset)),
                    &src_dir,
                    &app_dir,
                    &no_ignored,
                    &watch_files,
                    &[],
                    true,
                ),
                "expected rebuild after failure for {asset}"
            );
            // While the build is healthy, unimported assets stay filtered out.
            assert!(
                !super::should_rebuild(
                    &created(raw_app.join(asset)),
                    &src_dir,
                    &app_dir,
                    &no_ignored,
                    &watch_files,
                    &[],
                    false,
                ),
                "unexpected rebuild while healthy for {asset}"
            );
        }

        // Unrelated docs and excluded directories remain skipped after failure.
        for skipped in [
            "README.md",
            ".nsh/assets/icon.svg",
            "node_modules/pkg/a.png",
        ] {
            assert!(
                !super::should_rebuild(
                    &created(raw_app.join(skipped)),
                    &src_dir,
                    &app_dir,
                    &no_ignored,
                    &watch_files,
                    &[],
                    true,
                ),
                "unexpected rebuild after failure for {skipped}"
            );
        }
    }

    #[test]
    fn dev_session_filters_by_watch_files_and_recovers_across_rebuilds() {
        use notify::{
            Event, EventKind,
            event::{CreateKind, DataChange, ModifyKind, RemoveKind},
        };

        for release in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "nsh-dev-watch-lifecycle-{release}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("tests")).unwrap();
            std::fs::create_dir_all(dir.join("locales")).unwrap();
            std::fs::write(
                dir.join("nsh.json"),
                r#"{
                    "name": "Watch lifecycle",
                    "resolve": { "alias": { "./label": "./active-label.ts" } }
                }"#,
            )
            .unwrap();
            std::fs::write(dir.join("locales/en.json"), r#"{"hello":"Hello"}"#).unwrap();
            std::fs::write(dir.join("label.ts"), "export const label = 'shadowed';\n").unwrap();
            std::fs::write(
                dir.join("active-label.ts"),
                "export const label = 'active';\n",
            )
            .unwrap();
            std::fs::write(dir.join("tests/unused.ts"), "export const unused = true;\n").unwrap();
            let entry = dir.join("App.tsx");
            let initial_app = "import { mount, Text } from 'nsh';\n\
                import { label } from './label';\n\
                mount(() => <Text>{label}</Text>);\n";
            std::fs::write(&entry, initial_app).unwrap();

            let session =
                super::DevSession::start(&entry, super::Listen::new(0, false), release, None, None)
                    .unwrap();
            assert!(!session.build_failed.get());

            let modified = |path: std::path::PathBuf| {
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
            };
            let removed = |path: std::path::PathBuf| {
                Event::new(EventKind::Remove(RemoveKind::File)).add_path(path)
            };
            let created = |path: std::path::PathBuf| {
                Event::new(EventKind::Create(CreateKind::File)).add_path(path)
            };

            assert!(!session.should_rebuild(&modified(dir.join("tests/unused.ts"))));
            assert!(!session.should_rebuild(&modified(dir.join("label.ts"))));
            assert!(session.should_rebuild(&modified(dir.join("active-label.ts"))));
            assert!(session.should_rebuild(&modified(dir.join("nsh.json"))));
            assert!(session.should_rebuild(&modified(dir.join("locales/en.json"))));
            assert!(session.should_rebuild(&created(dir.join("locales/ja.yml"))));

            std::fs::remove_file(dir.join("active-label.ts")).unwrap();
            assert!(session.should_rebuild(&removed(dir.join("active-label.ts"))));

            // Point App.tsx at a missing module so the rebuild fails, then verify
            // creating the missing file triggers recovery and restores strict filtering.
            std::fs::write(&entry, initial_app.replace("./label", "./new-label")).unwrap();
            session.rebuild();
            assert!(session.build_failed.get());

            std::fs::write(
                dir.join("new-label.ts"),
                "export const label = 'recovered';\n",
            )
            .unwrap();
            assert!(session.should_rebuild(&created(dir.join("new-label.ts"))));

            session.rebuild();
            assert!(!session.build_failed.get());
            assert!(session.should_rebuild(&modified(dir.join("new-label.ts"))));
            assert!(!session.should_rebuild(&modified(dir.join("tests/unused.ts"))));
            assert!(!session.should_rebuild(&modified(dir.join("active-label.ts"))));

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn glob_patterns_rebuild_matching_new_files_under_watch_filter() {
        use std::collections::HashSet;

        use notify::{
            Event, EventKind,
            event::{CreateKind, DataChange, ModifyKind},
        };
        use nsh_bundler::GlobDir;

        let made = std::env::temp_dir().join(format!("nsh-glob-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&made);
        for dir in [
            "data",
            "content/posts",
            "previews",
            "design/pages",
            "tools",
            "locales",
        ] {
            std::fs::create_dir_all(made.join(dir)).unwrap();
        }
        let dir = dunce::canonicalize(&made).unwrap();
        for file in [
            "nsh.json",
            "App.tsx",
            "data/strings.json",
            "content/posts/one.json",
            "previews/Button.preview.tsx",
            "design/pages/a.json",
            "tools/nsh.json",
        ] {
            std::fs::write(dir.join(file), "{}").unwrap();
        }
        let saved = |path: std::path::PathBuf| {
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path)
        };
        let created = |path: std::path::PathBuf| {
            Event::new(EventKind::Create(CreateKind::File)).add_path(path)
        };
        let watch_files: HashSet<std::path::PathBuf> =
            [dir.join("App.tsx"), dir.join("data/strings.json")]
                .into_iter()
                .collect();
        let globs = [
            GlobDir::new(dir.join("content"), "**/*.json"),
            GlobDir::new(dir.join("previews"), "**/*.preview.tsx"),
        ];
        let rebuilds = |event: &Event| {
            super::should_rebuild(event, &dir, &dir, &[], &watch_files, &globs, false)
        };
        // Watch-listed files, app config, locales, and in-app glob matches
        // (including newly created JSON and TSX files) trigger rebuilds.
        assert!(rebuilds(&saved(dir.join("App.tsx"))));
        assert!(rebuilds(&saved(dir.join("nsh.json"))));
        assert!(rebuilds(&saved(dir.join("data/strings.json"))));
        assert!(rebuilds(&saved(dir.join("content/posts/one.json"))));
        assert!(rebuilds(&created(dir.join("content/posts/two.json"))));
        assert!(rebuilds(&created(dir.join("previews/Card.preview.tsx"))));
        assert!(rebuilds(&created(dir.join("locales/new.json"))));
        assert!(rebuilds(&created(dir.join("locales/fr/app.json"))));
        // Unimported design data, unrelated scripts, and nested nsh.json do not.
        assert!(!rebuilds(&saved(dir.join("design/pages/a.json"))));
        assert!(!rebuilds(&created(dir.join("design/pages/b.json"))));
        assert!(!rebuilds(&saved(dir.join("tools/nsh.json"))));
        assert!(!rebuilds(&created(dir.join("previews/helper.tsx"))));
        // Non-canonical paths (symlinks) still match watch_files and globs.
        #[cfg(unix)]
        {
            let link = std::env::temp_dir().join(format!("nsh-glob-link-{}", std::process::id()));
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            assert!(rebuilds(&saved(link.join("data/strings.json"))));
            assert!(rebuilds(&created(link.join("content/posts/three.json"))));
            assert!(!rebuilds(&saved(link.join("design/pages/a.json"))));
            std::fs::remove_file(&link).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn direct_notify_endpoint_authenticates_triggers_immediate_rebuild_and_deduplicates_os_events()
    {
        use std::{
            io::{Read, Write},
            net::TcpStream,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            time::{Duration, Instant},
        };

        let dir =
            std::env::temp_dir().join(format!("nsh-direct-notify-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let card = dir.join("src/Card.tsx");
        let entry = dir.join("App.tsx");
        std::fs::write(
            &card,
            "import { Text } from \"nsh\";\n\
             export function Card() { return <Text>v1</Text>; }\n",
        )
        .unwrap();
        std::fs::write(
            &entry,
            "import { mount, View } from \"nsh\";\n\
             import { Card } from \"./src/Card\";\n\
             export function App() { return <View><Card /></View>; }\n\
             mount(App);\n",
        )
        .unwrap();

        let session =
            super::DevSession::start(&entry, Listen::new(0, false), false, None, None).unwrap();
        let port = session.port();
        let token = session
            ._attach
            .as_ref()
            .expect("attach file created")
            .token()
            .to_owned();

        // Helper to POST raw HTTP/1.1 to `/__nsh_notify`.
        let post_notify = |extra_headers: &str, body: &str| -> String {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = format!(
                "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
                nsh_dev::protocol::NOTIFY_PATH,
                body.len()
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            resp
        };

        let body = serde_json::json!({ "files": [card.to_string_lossy()] }).to_string();

        // 1. Missing or wrong token is rejected with 401; browser Origin with 403.
        let unauth = post_notify("", &body);
        assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");
        let wrong = post_notify("X-Nsh-Token: bad-token\r\n", &body);
        assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");
        let browser = post_notify(
            &format!("X-Nsh-Token: {token}\r\nOrigin: http://127.0.0.1:{port}\r\n"),
            &body,
        );
        assert!(browser.starts_with("HTTP/1.1 403"), "{browser}");

        // 2. Unit-check `RecentDirect` deduplication: same content deduplicated,
        //    subsequent modification is NOT deduplicated.
        let mut dedup = super::RecentDirect::default();
        let now = Instant::now();
        dedup.record(std::slice::from_ref(&card), now);
        assert!(dedup.is_duplicate(std::slice::from_ref(&card), now + Duration::from_millis(15)));

        // Write v2 to disk before starting the watcher -> dedup detects new content
        // hash, and neither Linux inotify nor Windows ReadDirectoryChangesW can race
        // with the HTTP POST below. On macOS, pause briefly so FSEvents' stream
        // advances past this pre-watch write before `session.watch` attaches.
        std::fs::write(
            &card,
            "import { Text } from \"nsh\";\n\
             export function Card() { return <Text>v2</Text>; }\n",
        )
        .unwrap();
        assert!(!dedup.is_duplicate(std::slice::from_ref(&card), now + Duration::from_millis(20)));
        #[cfg(target_os = "macos")]
        std::thread::sleep(Duration::from_millis(300));

        // 3. Valid direct notify triggers one immediate watch-loop rebuild (builds 1 -> 2)
        //    and any trailing OS watcher event is deduplicated (no 3rd rebuild).
        assert_eq!(session.builds.get(), 1);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let card_str = card.to_string_lossy().into_owned();
        let poster = std::thread::spawn(move || {
            // Give watch_until a moment to attach its notify handler.
            std::thread::sleep(Duration::from_millis(50));
            let body = serde_json::json!({ "files": [card_str] }).to_string();
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let req = format!(
                "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Nsh-Token: {token}\r\n\r\n{body}",
                nsh_dev::protocol::NOTIFY_PATH,
                body.len()
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
            // Wait long enough for any trailing OS watcher event + DEBOUNCE to arrive.
            std::thread::sleep(Duration::from_millis(250));
            stop_bg.store(true, Ordering::Relaxed);
        });
        session.watch(|| Ok(stop.load(Ordering::Relaxed))).unwrap();
        poster.join().unwrap();
        assert_eq!(
            session.builds.get(),
            2,
            "direct notify should trigger exactly 1 rebuild and deduplicate trailing OS watch event"
        );
        // Confirm incremental HotBundler handled that rebuild!
        assert!(session.hot_bundler.borrow().is_some(), "hot bundler");

        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_filter_drops_ignored_components_and_preserves_project_under_scratch_dir() {
        use notify::{
            Event, EventKind,
            event::{AccessKind, DataChange, ModifyKind},
        };

        let outer = std::env::temp_dir()
            .join(format!("nsh-watch-filter-{}", std::process::id()))
            .join("artifacts-temp")
            .join("live-scratch")
            .join("app");
        let _ = std::fs::remove_dir_all(&outer);
        std::fs::create_dir_all(outer.join("src")).unwrap();

        let filter = super::WatchFilter::new([outer.clone()], []);
        let modify = |paths: &[std::path::PathBuf]| {
            let mut ev = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)));
            ev.paths = paths.to_vec();
            ev
        };

        for rel in [
            "target/debug/deps/app.d",
            ".nsh/rust/target/debug/host",
            "node_modules/pkg/index.js",
            ".git/index.lock",
            "artifacts-temp/run.log",
            "dist/bundle.js",
            "crates/sub/target/lib.rlib",
        ] {
            let mut ev = modify(&[outer.join(rel)]);
            assert!(
                !filter.should_keep_event(&mut ev),
                "expected {rel} to be pre-filtered"
            );
        }

        let mut read_ev =
            Event::new(EventKind::Access(AccessKind::Read)).add_path(outer.join("src/Card.tsx"));
        assert!(!filter.should_keep_event(&mut read_ev));

        let mut mixed = modify(&[
            outer.join("target/debug/foo.d"),
            outer.join("src/Card.tsx"),
            outer.join(".nsh/cache.json"),
        ]);
        assert!(filter.should_keep_event(&mut mixed));
        assert_eq!(mixed.paths, vec![outer.join("src/Card.tsx")]);

        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("nsh-watch-filter-{}", std::process::id())),
        );
    }

    #[test]
    fn selective_root_watch_skips_ignored_dirs_and_discovers_new_top_level_source_dirs() {
        use std::{
            path::{Path, PathBuf},
            sync::Arc,
            time::{Duration, Instant},
        };

        use notify::{Config, EventHandler, PollWatcher, RecursiveMode, Watcher, WatcherKind};

        struct RecordingWatcher {
            calls: Vec<(PathBuf, RecursiveMode)>,
        }

        impl Watcher for RecordingWatcher {
            fn new<F: EventHandler>(_event_handler: F, _config: Config) -> notify::Result<Self> {
                Ok(Self { calls: Vec::new() })
            }
            fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
                self.calls.push((path.to_path_buf(), mode));
                Ok(())
            }
            fn unwatch(&mut self, _path: &Path) -> notify::Result<()> {
                Ok(())
            }
            fn kind() -> WatcherKind {
                WatcherKind::PollWatcher
            }
        }

        let _ = PollWatcher::kind();
        let root = std::env::temp_dir().join(format!("nsh-selective-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [
            "src",
            "locales",
            "target/debug",
            ".nsh/rust",
            "node_modules/pkg",
            ".git/objects",
            "artifacts-temp/tmp",
            "dist/win",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("App.tsx"), "export default null;\n").unwrap();

        let mut recorder = RecordingWatcher { calls: Vec::new() };
        let mut selective = super::SelectiveRoots::new(Vec::new());
        selective.watch_root(&mut recorder, &root).unwrap();

        assert!(
            recorder
                .calls
                .contains(&(root.clone(), RecursiveMode::NonRecursive)),
            "project root must be watched NonRecursive: {:?}",
            recorder.calls
        );
        assert!(
            !recorder
                .calls
                .contains(&(root.clone(), RecursiveMode::Recursive))
        );
        assert!(
            recorder
                .calls
                .contains(&(root.join("src"), RecursiveMode::Recursive))
        );
        assert!(
            recorder
                .calls
                .contains(&(root.join("locales"), RecursiveMode::Recursive))
        );
        for ignored in [
            "target",
            ".nsh",
            "node_modules",
            ".git",
            "artifacts-temp",
            "dist",
        ] {
            assert!(
                !recorder.calls.iter().any(|(p, _)| p == &root.join(ignored)),
                "must not attach kernel watch to {ignored}: {:?}",
                recorder.calls
            );
        }

        // Verify live `notify::recommended_watcher` drops `.nsh`/`target`/`artifacts-temp`
        // before mpsc while catching new top-level directories (`features/Hero.tsx`).
        let filter = Arc::new(super::WatchFilter::new([root.clone()], []));
        let cb_filter = filter.clone();
        let (tx, rx) = std::sync::mpsc::channel::<super::WatchMsg>();
        let mut live_watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(mut event) = event
                    && cb_filter.should_keep_event(&mut event)
                {
                    let _ = tx.send(super::WatchMsg::Fs(event));
                }
            })
            .unwrap();
        let mut live_selective = super::SelectiveRoots::new(Vec::new());
        live_selective.watch_root(&mut live_watcher, &root).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        while rx.try_recv().is_ok() {}

        for i in 0..20 {
            std::fs::write(root.join(format!("target/debug/out-{i}.d")), "x").unwrap();
            std::fs::write(root.join(format!(".nsh/rust/gen-{i}.rs")), "x").unwrap();
            std::fs::write(root.join(format!("artifacts-temp/tmp/log-{i}.txt")), "x").unwrap();
        }
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            rx.try_recv().is_err(),
            "writes inside target/, .nsh/, and artifacts-temp/ must never enqueue WatchMsg"
        );

        let hero = root.join("features/hero/Hero.tsx");
        std::fs::create_dir_all(hero.parent().unwrap()).unwrap();
        std::fs::write(&hero, "export const Hero = () => null;\n").unwrap();
        let canon_hero = dunce::canonicalize(&hero).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found_hero = false;
        while let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            let discovered = live_selective.absorb_new_subdirs(&mut live_watcher, msg.paths());
            if msg
                .paths()
                .iter()
                .chain(discovered.iter())
                .any(|p| p == &hero || dunce::canonicalize(p).ok().as_ref() == Some(&canon_hero))
            {
                found_hero = true;
                break;
            }
        }
        assert!(
            found_hero,
            "new top-level source subdir file must be discovered"
        );

        drop(live_watcher);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn use_release_bundle_false_when_not_release() {
        assert!(!super::use_release_bundle(false, None));
    }

    #[test]
    fn use_release_bundle_true_when_release_without_design_socket() {
        assert!(super::use_release_bundle(true, None));
    }

    #[test]
    fn use_release_bundle_true_when_release_with_empty_design_socket() {
        assert!(super::use_release_bundle(
            true,
            Some(std::ffi::OsStr::new(""))
        ));
    }

    #[test]
    fn use_release_bundle_false_when_release_with_unix_design_socket() {
        assert!(!super::use_release_bundle(
            true,
            Some(std::ffi::OsStr::new("/tmp/design.sock"))
        ));
    }

    #[test]
    fn use_release_bundle_false_when_release_with_tcp_design_socket() {
        assert!(!super::use_release_bundle(
            true,
            Some(std::ffi::OsStr::new("tcp:127.0.0.1:45678"))
        ));
    }

    #[test]
    fn a_rust_change_waits_for_a_reload_when_a_host_asks() {
        use super::{Devices, RustChange, rust_change};
        // No host asks: the session starts again at once, building nothing.
        assert_eq!(
            rust_change(0, || panic!("no prebuild"), || panic!(), |_| panic!()),
            RustChange::Restart
        );
        // A host asks: the build runs while the app does, and the session
        // goes on until the host reloads.
        let mut offered = false;
        assert_eq!(
            rust_change(1, || Ok(()), || offered = true, |_| panic!()),
            RustChange::Wait
        );
        assert!(offered);
        // A build that fails is reported, and the session goes on too.
        let mut reported = None;
        assert_eq!(
            rust_change(
                1,
                || Err(anyhow::anyhow!("error[E0308]")),
                || panic!(),
                |e| reported = Some(e.to_string())
            ),
            RustChange::Wait
        );
        assert_eq!(reported.as_deref(), Some("error[E0308]"));
        // The host's reload is what ends it.
        let devices = Devices::default();
        assert!(!devices.reload.load(std::sync::atomic::Ordering::Relaxed));
        devices.on_event(nsh_dev::ClientEvent::Reload {
            device: "macOS".into(),
        });
        assert!(devices.reload.load(std::sync::atomic::Ordering::Relaxed));
    }
}
