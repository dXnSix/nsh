//! Where `--headless` runs a development host (`nsh test --target <platform>
//! --headless`, `nsh run --headless`): nothing shows on this machine's
//! screen, and nothing the run started is left running after it.
//!
//! - macOS, Windows and GPUI: the host keeps its windows off the screen
//!   itself (its own `--headless`).
//! - Linux: the host runs on an X server of the run's own without a screen
//!   ([`VirtualDisplay`]).
//! - iOS: a simulator in a device set of NSH's own ([`Simulator`]), which
//!   Simulator.app and DeviceHub do not list, so neither opens a window for
//!   it, and the simulators in use keep what they show.
//! - Android: an emulator without a window, on a virtual device of NSH's own
//!   ([`Emulator`]).
//! - The web and the terminal hosts never show anything.
//!
//! The simulated devices stay on disk (in the CLI's cache), so a later run
//! only starts them. Runs at the same time each take a device of their own
//! ([`Slot`]).

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use serde::Deserialize;

use crate::{android::Sdk, ui};

/// The most devices of one kind at the same time.
const SLOTS: usize = 16;

/// The place of one run among those at the same time: its number, kept by a
/// lock on a file the system releases with the process, however it ends.
struct Slot {
    number: usize,
    #[expect(dead_code, reason = "holds the lock")]
    lock: fs::File,
}

impl Slot {
    /// The first free slot in `dir`.
    fn take(dir: &Path) -> anyhow::Result<Slot> {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        for number in 0..SLOTS {
            let path = dir.join(format!("{number}.lock"));
            let lock =
                fs::File::create(&path).with_context(|| format!("create {}", path.display()))?;
            match lock.try_lock() {
                Ok(()) => return Ok(Slot { number, lock }),
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(err)) => {
                    return Err(err).with_context(|| format!("lock {}", path.display()));
                }
            }
        }
        bail!(
            "{SLOTS} headless runs hold every device in {}",
            dir.display()
        )
    }

    /// `name`, told apart from the other slots'.
    fn name(&self, name: &str) -> String {
        match self.number {
            0 => name.to_owned(),
            n => format!("{name} {}", n + 1),
        }
    }
}

/// The directory of the headless devices.
fn home() -> anyhow::Result<PathBuf> {
    Ok(crate::check::cache()?.join("headless"))
}

/// What to stop before a signal ends this process, in the order it started.
static STOPS: Mutex<Vec<(usize, Stop)>> = Mutex::new(Vec::new());

type Stop = Box<dyn Fn() + Send>;

/// Until dropped, Ctrl-C and SIGTERM run a closure before they end this
/// process, which what it started would outlive, unseen. A command that ends
/// by itself when asked to ([`ui::Stoppable`]) undoes it as it returns
/// instead.
pub(crate) struct OnStop {
    id: usize,
    _stoppable: ui::Stoppable,
}

impl OnStop {
    pub(crate) fn new(stop: impl Fn() + Send + 'static) -> OnStop {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        static WATCH: std::sync::Once = std::sync::Once::new();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut stops = stops();
        stops.push((id, Box::new(stop)));
        let stoppable = ui::Stoppable::new();
        drop(stops);
        WATCH.call_once(|| {
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(Duration::from_millis(50));
                    if !ui::stop_requested() {
                        continue;
                    }
                    // Held to the end: what is dropped meanwhile waits.
                    let stops = self::stops();
                    if stops.is_empty() || ui::stoppables() > stops.len() {
                        continue;
                    }
                    run_stops(&stops);
                    ui::exit_if_stopped();
                }
            });
        });
        OnStop {
            id,
            _stoppable: stoppable,
        }
    }
}

impl Drop for OnStop {
    fn drop(&mut self) {
        stops().retain(|(id, _)| *id != self.id);
    }
}

/// Stops what is still there as the command ends.
pub(crate) fn stop_all() {
    run_stops(&stops());
}

fn run_stops(stops: &[(usize, Stop)]) {
    for (_, stop) in stops.iter().rev() {
        stop();
    }
}

fn stops() -> std::sync::MutexGuard<'static, Vec<(usize, Stop)>> {
    STOPS.lock().unwrap_or_else(|e| e.into_inner())
}

// --- iOS -----------------------------------------------------------------------------------

/// An iOS simulator a development host runs in.
pub(crate) struct Simulator {
    pub(crate) udid: String,
    /// The device set it is in; `None`: the user's.
    set: Option<PathBuf>,
    /// A headless one, shut down as this drops.
    booted: Option<Booted>,
}

/// A headless simulator from its boot on.
struct Booted {
    /// Whether it still runs.
    running: Arc<Mutex<bool>>,
    _on_stop: OnStop,
    /// Its place, given back last.
    _slot: Slot,
}

#[derive(Deserialize)]
struct DeviceList {
    devices: std::collections::BTreeMap<String, Vec<SimulatedDevice>>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SimulatedDevice {
    udid: String,
    name: String,
    state: String,
    #[serde(default)]
    is_available: bool,
    device_type_identifier: Option<String>,
}

impl Simulator {
    /// The simulator `udid` of the user's.
    pub(crate) fn shown(udid: String) -> Simulator {
        Simulator {
            udid,
            set: None,
            booted: None,
        }
    }

    /// Boots a simulator nothing shows: one like `wanted` (the name or UDID
    /// of one of the user's, the same device on the same iOS), else like the
    /// newest iPhone, in a set of NSH's own.
    pub(crate) fn headless(wanted: Option<&str>) -> anyhow::Result<Simulator> {
        let (runtime, like) = like(&list(None)?, wanted)?;
        let kind = like
            .device_type_identifier
            .as_deref()
            .with_context(|| format!("simctl does not say what device {} is", like.name))?;
        let home = home()?;
        let set = home.join("simulators");
        fs::create_dir_all(&set).with_context(|| format!("create {}", set.display()))?;
        let key = |id: &str| id.rsplit('.').next().unwrap_or(id).to_owned();
        let slot = Slot::take(&home.join("locks").join(format!(
            "{}-{}",
            key(kind),
            key(&runtime)
        )))?;
        // Named after its model, whatever the user's is named: the place is
        // the model's.
        let name = slot.name(&key(kind).replace('-', " "));
        let made = list(Some(&set))?
            .devices
            .remove(&runtime)
            .unwrap_or_default()
            .into_iter()
            .find(|d| {
                d.name == name
                    && d.device_type_identifier.as_deref() == Some(kind)
                    && d.is_available
            });
        let in_set = |args: &[&str]| crate::run::simctl_in(Some(&set), args, &[]);
        let first = made.is_none();
        let (udid, state) = match made {
            Some(device) => (device.udid, device.state),
            None => {
                let udid = in_set(&["create", &name, kind, &runtime])?;
                (udid.trim().to_owned(), "Shutdown".to_owned())
            }
        };
        let running = Arc::new(Mutex::new(true));
        let on_stop = OnStop::new({
            let (set, udid, running) = (set.clone(), udid.clone(), running.clone());
            move || shut_down(&set, &udid, &running)
        });
        let simulator = Simulator {
            udid,
            set: Some(set.clone()),
            booted: Some(Booted {
                running,
                _on_stop: on_stop,
                _slot: slot,
            }),
        };
        let step = ui::Step::start(if first {
            format!("booting a headless {} for the first time", like.name)
        } else {
            format!("booting a headless {}", like.name)
        });
        // A run that was killed leaves it booted.
        if state != "Booted" {
            simulator.simctl(&["boot", &simulator.udid])?;
        }
        // Apps launched before the boot completes are sent to the background
        // when SpringBoard comes up.
        simulator.simctl(&["bootstatus", &simulator.udid, "-b"])?;
        step.done(format!("booted a headless {}", like.name));
        Ok(simulator)
    }

    /// `xcrun simctl` on the set the simulator is in.
    pub(crate) fn simctl(&self, args: &[&str]) -> anyhow::Result<String> {
        self.simctl_with_env(args, &[])
    }

    /// [`simctl`](Self::simctl) with variables in its environment
    /// ([`crate::run::simctl_app_env`]).
    pub(crate) fn simctl_with_env(
        &self,
        args: &[&str],
        env: &[(String, std::ffi::OsString)],
    ) -> anyhow::Result<String> {
        crate::run::simctl_in(self.set.as_deref(), args, env)
    }

    /// Installs the app bundle at `app`, whose id is `id`. A headless one
    /// keeps what an earlier run installed while it is the same: copying a
    /// host of hundreds of megabytes takes longer than booting the simulator.
    pub(crate) fn install(&self, app: &Path, id: &str) -> anyhow::Result<()> {
        let (Some(_), Some(set)) = (&self.booted, &self.set) else {
            self.simctl(&["install", &self.udid, &app.to_string_lossy()])?;
            return Ok(());
        };
        let record = set.join(format!("{}.{id}.installed", self.udid));
        let build = signed_build(app)?;
        if fs::read_to_string(&record).ok().as_deref() == Some(build.as_str())
            && self
                .simctl(&["get_app_container", &self.udid, id, "app"])
                .is_ok()
        {
            return Ok(());
        }
        let _ = fs::remove_file(&record);
        self.simctl(&["install", &self.udid, &app.to_string_lossy()])?;
        fs::write(&record, build).with_context(|| format!("write {}", record.display()))
    }
}

impl Drop for Simulator {
    fn drop(&mut self) {
        if let (Some(booted), Some(set)) = (&self.booted, &self.set) {
            shut_down(set, &self.udid, &booted.running);
        }
    }
}

/// Shuts a headless simulator down, once.
fn shut_down(set: &Path, udid: &str, running: &Mutex<bool>) {
    let mut running = running.lock().unwrap_or_else(|e| e.into_inner());
    if !std::mem::take(&mut *running) {
        return;
    }
    if let Err(err) = crate::run::simctl_in(Some(set), &["shutdown", udid], &[]) {
        ui::warn(format!("the headless simulator is still running: {err:#}"));
    }
}

/// What tells one signed build of the app bundle at `app` from another: the
/// seal over its files, and its executable's size and the time it was
/// written (signing writes it).
fn signed_build(app: &Path) -> anyhow::Result<String> {
    use std::fmt::Write as _;

    use sha2::{Digest as _, Sha256};
    let mut hash = Sha256::new();
    for file in ["_CodeSignature/CodeResources", "Info.plist"] {
        let path = app.join(file);
        hash.update(fs::read(&path).with_context(|| format!("read {}", path.display()))?);
    }
    let info = plist::Value::from_file(app.join("Info.plist"))?;
    let executable = info
        .as_dictionary()
        .and_then(|info| info.get("CFBundleExecutable")?.as_string())
        .context("the app names no executable")?;
    let mut build = crate::run::build_stamp(&app.join(executable))?;
    for byte in hash.finalize() {
        write!(build, "{byte:02x}")?;
    }
    Ok(build)
}

fn list(set: Option<&Path>) -> anyhow::Result<DeviceList> {
    let json = crate::run::simctl_in(set, &["list", "devices", "available", "--json"], &[])?;
    Ok(serde_json::from_str(&json)?)
}

/// The simulator of `list` a headless one is made like, with its runtime:
/// `wanted` (a name or UDID), else the newest iPhone Pro, else the newest
/// iPhone. One that is booted is no better: a run does not depend on what is
/// open.
fn like(list: &DeviceList, wanted: Option<&str>) -> anyhow::Result<(String, SimulatedDevice)> {
    // Runtimes sort by version within a platform; newest last.
    let devices: Vec<(&String, &SimulatedDevice)> = list
        .devices
        .iter()
        .filter(|(runtime, _)| runtime.contains("SimRuntime.iOS"))
        .rev()
        .flat_map(|(runtime, devices)| devices.iter().map(move |d| (runtime, d)))
        .filter(|(_, d)| d.is_available)
        .collect();
    let find = |test: &dyn Fn(&SimulatedDevice) -> bool| {
        devices
            .iter()
            .find(|(_, d)| test(d))
            .map(|(runtime, d)| ((*runtime).clone(), (*d).clone()))
    };
    match wanted {
        Some(wanted) => find(&|d| d.udid == wanted || d.name == wanted)
            .with_context(|| format!("no available simulator named {wanted}")),
        None => find(&|d| d.name.starts_with("iPhone") && d.name.contains("Pro"))
            .or_else(|| find(&|d| d.name.starts_with("iPhone")))
            .context(
                "no iOS simulator available: install one with `xcodebuild -downloadPlatform iOS`",
            ),
    }
}

// --- Android -------------------------------------------------------------------------------

/// How long an emulator may take to start: its first start, on a machine
/// that only emulates the CPU, takes minutes.
const EMULATOR_BOOT: Duration = Duration::from_secs(600);

/// How long an emulator may take to save its state and quit.
const EMULATOR_QUIT: Duration = Duration::from_secs(60);

/// The first console port tried: past the ports emulators started by hand
/// and Android Studio take.
const FIRST_PORT: u16 = 5600;

/// The Android device a development host runs on.
pub(crate) struct AndroidDevice {
    pub(crate) serial: String,
    /// The emulator started for the run, if one was.
    #[expect(dead_code, reason = "quits as it drops")]
    emulator: Option<Emulator>,
}

impl AndroidDevice {
    /// The device `adb` lists ([`crate::android::device`]).
    pub(crate) fn connected(sdk: &Sdk, wanted: Option<&str>) -> anyhow::Result<AndroidDevice> {
        Ok(AndroidDevice {
            serial: crate::android::device(sdk, wanted)?,
            emulator: None,
        })
    }

    /// A device nothing shows on this machine's screen. The one `wanted` or
    /// `ANDROID_SERIAL` names when it is connected; the virtual device
    /// `wanted` names, started without a window and left as it was; else an
    /// emulator on a virtual device of NSH's own.
    pub(crate) fn headless(sdk: &Sdk, wanted: Option<&str>) -> anyhow::Result<AndroidDevice> {
        if let Some(serial) = crate::android::named_device(sdk, wanted)? {
            return Ok(AndroidDevice {
                serial,
                emulator: None,
            });
        }
        let emulator = match wanted {
            Some(avd) => Emulator::start_users(sdk, avd)?,
            None => Emulator::start_own(sdk)?,
        };
        Ok(AndroidDevice {
            serial: emulator.serial.clone(),
            emulator: Some(emulator),
        })
    }
}

/// An emulator without a window, quit as this drops.
struct Emulator {
    serial: String,
    process: Arc<EmulatorProcess>,
    _on_stop: OnStop,
    /// Its place, given back last.
    _slot: Slot,
}

struct EmulatorProcess {
    adb: PathBuf,
    serial: String,
    child: Mutex<Child>,
    /// The record of a virtual device of NSH's own that runs
    /// ([`quit_leftover`]).
    record: Option<PathBuf>,
}

impl Emulator {
    /// Starts one on a virtual device of NSH's own: a phone with the newest
    /// system image installed. Its state is saved as it quits, which the
    /// next start resumes from.
    fn start_own(sdk: &Sdk) -> anyhow::Result<Emulator> {
        let image = system_image(&sdk.root().join("system-images"))?;
        let home = home()?;
        let slot = Slot::take(&home.join("locks").join("android"))?;
        let name = format!("nsh-{}-{}-{}", image.api, image.tag, slot.number + 1);
        let avds = home.join("avd");
        write_avd(&avds, &name, &image)?;
        let record = avds.join(format!("{name}.running"));
        quit_leftover(sdk, &name, &record)?;
        let mut command = emulator(sdk)?;
        command.env("ANDROID_AVD_HOME", &avds).args(["-avd", &name]);
        Emulator::start(
            sdk,
            command,
            slot,
            Some(record),
            &format!("Android {}", image.api),
        )
    }

    /// Starts one on the user's virtual device `avd`, which keeps the state
    /// it has.
    fn start_users(sdk: &Sdk, avd: &str) -> anyhow::Result<Emulator> {
        let known = emulator(sdk)?
            .arg("-list-avds")
            .output()
            .context("run emulator -list-avds")?;
        let known = String::from_utf8_lossy(&known.stdout).into_owned();
        if !known.lines().any(|name| name.trim() == avd) {
            bail!(
                "no Android device {avd} (--device) is connected (see `adb devices`), and no virtual device has that name (see `emulator -list-avds`)"
            );
        }
        let slot = Slot::take(&home()?.join("locks").join("android"))?;
        let mut command = emulator(sdk)?;
        command.args(["-avd", avd, "-read-only", "-no-snapshot-save"]);
        Emulator::start(sdk, command, slot, None, avd)
    }

    fn start(
        sdk: &Sdk,
        mut command: Command,
        slot: Slot,
        record: Option<PathBuf>,
        shown: &str,
    ) -> anyhow::Result<Emulator> {
        let port = free_port(FIRST_PORT + 2 * slot.number as u16)?;
        command.args([
            "-port",
            &port.to_string(),
            "-no-window",
            "-no-audio",
            "-no-boot-anim",
        ]);
        // Ctrl-C in the terminal reaches this process only, which has it save
        // its state and quit.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let step = ui::Step::start(format!("starting a headless {shown} emulator"));
        let (child, output) = ui::quiet(&mut command).context("run the Android emulator")?;
        let serial = format!("emulator-{port}");
        let pid = child.id();
        let process = Arc::new(EmulatorProcess {
            adb: sdk.adb(),
            serial: serial.clone(),
            child: Mutex::new(child),
            record,
        });
        let emulator = Emulator {
            serial: serial.clone(),
            _on_stop: OnStop::new({
                let process = process.clone();
                move || process.quit()
            }),
            process,
            _slot: slot,
        };
        if let Some(record) = &emulator.process.record {
            fs::write(record, format!("{serial} {pid}"))
                .with_context(|| format!("write {}", record.display()))?;
        }
        let deadline = Instant::now() + EMULATOR_BOOT;
        while !emulator.process.booted() {
            if let Some(status) = emulator.process.child().try_wait()? {
                bail!(
                    "the Android emulator exited with {status}\n{}",
                    output.text().trim()
                );
            }
            if Instant::now() >= deadline {
                bail!(
                    "the Android emulator did not start in {} s\n{}",
                    EMULATOR_BOOT.as_secs(),
                    output.text().trim()
                );
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        step.done(format!("started a headless {shown} emulator"));
        Ok(emulator)
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        self.process.quit();
    }
}

impl EmulatorProcess {
    fn child(&self) -> std::sync::MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn booted(&self) -> bool {
        adb(
            &self.adb,
            &self.serial,
            &["shell", "getprop", "sys.boot_completed"],
        )
        .is_some_and(|v| v == "1")
    }

    /// Asks it to quit and waits until it has: it saves its state first.
    fn quit(&self) {
        let mut child = self.child();
        if matches!(child.try_wait(), Ok(None)) {
            if adb(&self.adb, &self.serial, &["emu", "kill"]).is_some() {
                let deadline = Instant::now() + EMULATOR_QUIT;
                while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Some(record) = &self.record {
            let _ = fs::remove_file(record);
        }
    }
}

/// `adb <args>` on the device `serial`: its output, if it succeeds.
fn adb(adb: &Path, serial: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(adb)
        .args(["-s", serial])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Has the emulator a killed run left on NSH's virtual device `name` quit,
/// as `record` tells: a virtual device runs once. The place is this run's,
/// so no other run uses it.
fn quit_leftover(sdk: &Sdk, name: &str, record: &Path) -> anyhow::Result<()> {
    let Ok(left) = fs::read_to_string(record) else {
        return Ok(());
    };
    if let Some((serial, pid)) = left.split_once(' ') {
        let path = sdk.adb();
        // The port may be another emulator's by now.
        let is_it = adb(&path, serial, &["emu", "avd", "name"])
            .is_some_and(|answer| answer.lines().next().is_some_and(|l| l.trim() == name));
        if is_it {
            let step = ui::Step::start("stopping the emulator an earlier run left");
            let _ = adb(&path, serial, &["emu", "kill"]);
            let deadline = Instant::now() + EMULATOR_QUIT;
            let pid = pid.trim().parse().ok();
            while Instant::now() < deadline
                && (pid.is_some_and(is_running)
                    || adb(&path, serial, &["emu", "avd", "name"]).is_some())
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            step.finish();
        }
    }
    fs::remove_file(record).with_context(|| format!("remove {}", record.display()))
}

/// Whether the process `pid` runs (Windows: not known, so `false`).
fn is_running(pid: u32) -> bool {
    #[cfg(unix)]
    // SAFETY: signal 0 only asks whether the process is there.
    return unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn emulator(sdk: &Sdk) -> anyhow::Result<Command> {
    let exe = sdk
        .root()
        .join("emulator")
        .join(format!("emulator{}", std::env::consts::EXE_SUFFIX));
    if !exe.exists() {
        bail!("the Android emulator is not installed: install it with `sdkmanager emulator`");
    }
    let mut command = Command::new(exe);
    command
        .env("ANDROID_SDK_ROOT", sdk.root())
        .env("ANDROID_HOME", sdk.root())
        .stdin(Stdio::null());
    Ok(command)
}

/// The first even port from `first` on that is free with the one after it:
/// an emulator's console and its adb port.
fn free_port(first: u16) -> anyhow::Result<u16> {
    let free = |port| std::net::TcpListener::bind(("127.0.0.1", port)).is_ok();
    // The last port the emulator takes.
    (first..=5680)
        .step_by(2)
        .find(|&port| free(port) && free(port + 1))
        .context("no port is free for an Android emulator")
}

/// A system image of the SDK's a phone's virtual device runs.
#[derive(Debug, PartialEq)]
struct SystemImage {
    api: u32,
    tag: String,
    abi: String,
    /// `system-images/…/`, as a virtual device names it.
    path: String,
}

/// The tags of the images a phone runs, the better ones first: those made
/// for automated tests, without the apps a test does not use.
const IMAGE_TAGS: [&str; 5] = [
    "aosp_atd",
    "google_atd",
    "default",
    "google_apis",
    "google_apis_playstore",
];

/// The CPU an emulator runs at this machine's speed.
const HOST_ABI: &str = if cfg!(target_arch = "aarch64") {
    "arm64-v8a"
} else {
    "x86_64"
};

/// The newest image in `images` (the SDK's `system-images`) for this
/// machine's CPU.
fn system_image(images: &Path) -> anyhow::Result<SystemImage> {
    let mut best: Option<SystemImage> = None;
    let levels = fs::read_dir(images).ok().into_iter().flatten().flatten();
    for level in levels {
        let directory = level.file_name().to_string_lossy().into_owned();
        // `android-36`, or `android-37.0` as the SDK names minor releases.
        let Some(api) = directory
            .strip_prefix("android-")
            .and_then(|v| v.split('.').next())
            .and_then(|v| v.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(tag) = IMAGE_TAGS
            .iter()
            .find(|tag| level.path().join(tag).join(HOST_ABI).is_dir())
        else {
            continue;
        };
        if best.as_ref().is_none_or(|b| b.api < api) {
            best = Some(SystemImage {
                api,
                tag: (*tag).to_owned(),
                abi: HOST_ABI.to_owned(),
                path: format!("system-images/{directory}/{tag}/{HOST_ABI}/"),
            });
        }
    }
    best.with_context(|| {
        format!(
            "no Android system image for this machine: install one with `sdkmanager \"system-images;android-35;google_apis;{HOST_ABI}\"`"
        )
    })
}

/// Writes the virtual device `name` in `avds` unless it is there: a phone of
/// 1080 × 2400 pixels at 420 dpi (411 × 914 points), as the SDK's medium
/// phone.
fn write_avd(avds: &Path, name: &str, image: &SystemImage) -> anyhow::Result<()> {
    let dir = avds.join(format!("{name}.avd"));
    let ini = avds.join(format!("{name}.ini"));
    if ini.exists() && dir.join("config.ini").exists() {
        return Ok(());
    }
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let cpu = if image.abi == "x86_64" {
        "x86_64"
    } else {
        "arm64"
    };
    fs::write(
        dir.join("config.ini"),
        format!(
            "AvdId={name}\n\
             abi.type={abi}\n\
             avd.ini.encoding=UTF-8\n\
             disk.dataPartition.size=6G\n\
             hw.audioInput=no\n\
             hw.audioOutput=no\n\
             hw.camera.back=none\n\
             hw.camera.front=none\n\
             hw.cpu.arch={cpu}\n\
             hw.cpu.ncore=4\n\
             hw.gpu.enabled=yes\n\
             hw.gpu.mode=auto\n\
             hw.initialOrientation=portrait\n\
             hw.keyboard=yes\n\
             hw.lcd.density=420\n\
             hw.lcd.height=2400\n\
             hw.lcd.width=1080\n\
             hw.mainKeys=no\n\
             hw.ramSize=2G\n\
             image.sysdir.1={path}\n\
             tag.id={tag}\n",
            abi = image.abi,
            path = image.path,
            tag = image.tag,
        ),
    )?;
    // Last: a virtual device is there once this names it.
    fs::write(
        ini,
        format!(
            "avd.ini.encoding=UTF-8\npath={}\ntarget=android-{}\n",
            dir.display(),
            image.api
        ),
    )?;
    Ok(())
}

// --- Linux ---------------------------------------------------------------------------------

/// In-process Smithay headless Wayland compositor for `nsh test --target linux --mode offscreen`
/// (and `--headless`). Binds a private socket (`WAYLAND_DISPLAY=nsh-test-<pid>-<n>`) under
/// `XDG_RUNTIME_DIR=<work>` with `GDK_BACKEND=wayland` and defaults `GSK_RENDERER=cairo`
/// (zero `Xvfb`, zero `XTest`, zero host desktop interference).
#[cfg(target_os = "linux")]
pub(crate) struct VirtualDisplay {
    runtime_dir: PathBuf,
    socket_name: String,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    _on_stop: OnStop,
}

#[cfg(target_os = "linux")]
impl VirtualDisplay {
    /// Starts an in-process Smithay Wayland compositor whose socket lives in `work`.
    pub(crate) fn start(work: &Path) -> anyhow::Result<VirtualDisplay> {
        use std::{os::unix::fs::PermissionsExt as _, sync::atomic::AtomicBool, thread};

        use smithay::{
            delegate_compositor, delegate_data_device, delegate_output, delegate_seat,
            delegate_shm, delegate_xdg_shell,
            input::{Seat, SeatHandler, SeatState, keyboard::XkbConfig},
            output::{Mode, Output, PhysicalProperties, Subpixel},
            reexports::{
                calloop::{EventLoop, Interest, Mode as LoopMode, PostAction, generic::Generic},
                wayland_protocols::xdg::shell::server::xdg_toplevel,
                wayland_server::{
                    Client, Display, DisplayHandle,
                    backend::{ClientData, ClientId, DisconnectReason},
                    protocol::{wl_buffer::WlBuffer, wl_seat::WlSeat, wl_surface::WlSurface},
                },
            },
            utils::Serial,
            wayland::{
                buffer::BufferHandler,
                compositor::{
                    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
                    SurfaceAttributes, with_states,
                },
                output::OutputManagerState,
                selection::{
                    SelectionHandler,
                    data_device::{
                        ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                        ServerDndGrabHandler,
                    },
                },
                shell::xdg::{
                    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
                },
                shm::{ShmHandler, ShmState},
                socket::ListeningSocketSource,
            },
        };

        struct ClientState {
            compositor_state: CompositorClientState,
        }
        impl ClientData for ClientState {
            fn initialized(&self, _client_id: ClientId) {}
            fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
        }

        struct State {
            display_handle: DisplayHandle,
            compositor_state: CompositorState,
            xdg_shell_state: XdgShellState,
            shm_state: ShmState,
            _output_manager_state: OutputManagerState,
            seat_state: SeatState<Self>,
            data_device_state: DataDeviceState,
            started: Instant,
        }

        impl BufferHandler for State {
            fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
        }
        impl CompositorHandler for State {
            fn compositor_state(&mut self) -> &mut CompositorState {
                &mut self.compositor_state
            }
            fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
                &client.get_data::<ClientState>().unwrap().compositor_state
            }
            fn commit(&mut self, surface: &WlSurface) {
                let time = self.started.elapsed().as_millis() as u32;
                with_states(surface, |states| {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    let current = attrs.current();
                    if let Some(BufferAssignment::NewBuffer(buf)) = current.buffer.take() {
                        buf.release();
                    }
                    for cb in current.frame_callbacks.drain(..) {
                        cb.done(time);
                    }
                });
            }
        }
        impl XdgShellHandler for State {
            fn xdg_shell_state(&mut self) -> &mut XdgShellState {
                &mut self.xdg_shell_state
            }
            fn new_toplevel(&mut self, surface: ToplevelSurface) {
                surface.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Activated);
                });
                surface.send_configure();
            }
            fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
                let _ = surface.send_configure();
            }
            fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}
            fn reposition_request(
                &mut self,
                surface: PopupSurface,
                positioner: PositionerState,
                token: u32,
            ) {
                surface.with_pending_state(|state| {
                    state.geometry = positioner.get_geometry();
                    state.positioner = positioner;
                });
                surface.send_repositioned(token);
            }
        }
        impl ShmHandler for State {
            fn shm_state(&self) -> &ShmState {
                &self.shm_state
            }
        }
        impl SeatHandler for State {
            type KeyboardFocus = WlSurface;
            type PointerFocus = WlSurface;
            type TouchFocus = WlSurface;
            fn seat_state(&mut self) -> &mut SeatState<Self> {
                &mut self.seat_state
            }
            fn focus_changed(&mut self, _seat: &Seat<Self>, _focused: Option<&WlSurface>) {}
            fn cursor_image(
                &mut self,
                _seat: &Seat<Self>,
                _image: smithay::input::pointer::CursorImageStatus,
            ) {
            }
        }
        impl SelectionHandler for State {
            type SelectionUserData = ();
        }
        impl DataDeviceHandler for State {
            fn data_device_state(&self) -> &DataDeviceState {
                &self.data_device_state
            }
        }
        impl ClientDndGrabHandler for State {}
        impl ServerDndGrabHandler for State {}
        impl smithay::wayland::output::OutputHandler for State {}

        delegate_compositor!(State);
        delegate_xdg_shell!(State);
        delegate_shm!(State);
        delegate_seat!(State);
        delegate_data_device!(State);
        delegate_output!(State);

        static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(1);
        let runtime_dir = work.join(format!("wayland-{}", std::process::id()));
        fs::create_dir_all(&runtime_dir)
            .with_context(|| format!("create {}", runtime_dir.display()))?;
        let _ = fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700));

        let socket_name = format!(
            "nsh-test-{}-{}",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        );
        let socket_path = runtime_dir.join(&socket_name);
        let _ = fs::remove_file(&socket_path);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let bind_path = socket_path.clone();

        let thread = thread::Builder::new()
            .name("nsh-headless-wayland".into())
            .spawn(move || {
                let Ok(mut event_loop) = EventLoop::<State>::try_new() else {
                    let _ = ready_tx.send(Err("cannot create Wayland event loop".into()));
                    return;
                };
                let Ok(mut display) = Display::<State>::new() else {
                    let _ = ready_tx.send(Err("cannot create Smithay Wayland display".into()));
                    return;
                };
                let dh = display.handle();
                let compositor_state = CompositorState::new::<State>(&dh);
                let xdg_shell_state = XdgShellState::new::<State>(&dh);
                let shm_state = ShmState::new::<State>(&dh, vec![]);
                let output_manager_state = OutputManagerState::new_with_xdg_output::<State>(&dh);
                let mut seat_state = SeatState::new();
                let mut seat = seat_state.new_wl_seat(&dh, "seat0");
                let _ = seat.add_keyboard(XkbConfig::default(), 200, 25);
                let _ = seat.add_pointer();
                let data_device_state = DataDeviceState::new::<State>(&dh);

                let output = Output::new(
                    "headless-0".into(),
                    PhysicalProperties {
                        size: (0, 0).into(),
                        subpixel: Subpixel::Unknown,
                        make: "nsh".into(),
                        model: "headless".into(),
                    },
                );
                let mode = Mode {
                    size: (2560, 1600).into(),
                    refresh: 60_000,
                };
                output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
                output.set_preferred(mode);
                let _output_global = output.create_global::<State>(&dh);

                let listener =
                    match ListeningSocketSource::with_name(bind_path.to_string_lossy().as_ref()) {
                        Ok(l) => l,
                        Err(e) => {
                            let _ =
                                ready_tx.send(Err(format!("bind {}: {e}", bind_path.display())));
                            return;
                        }
                    };
                if let Err(e) =
                    event_loop
                        .handle()
                        .insert_source(listener, |stream, _, state: &mut State| {
                            let _ = state.display_handle.insert_client(
                                stream,
                                Arc::new(ClientState {
                                    compositor_state: CompositorClientState::default(),
                                }),
                            );
                        })
                {
                    let _ = ready_tx.send(Err(format!("register Wayland socket: {e}")));
                    return;
                }

                let display_fd = display.backend().poll_fd();
                let mut state = State {
                    display_handle: dh,
                    compositor_state,
                    xdg_shell_state,
                    shm_state,
                    _output_manager_state: output_manager_state,
                    seat_state,
                    data_device_state,
                    started: Instant::now(),
                };
                let fd_raw = std::os::fd::AsRawFd::as_raw_fd(&display_fd);
                let _ = event_loop.handle().insert_source(
                    Generic::new(
                        // SAFETY: `display` outlives `event_loop` in this thread.
                        unsafe { std::os::fd::BorrowedFd::borrow_raw(fd_raw) },
                        Interest::READ,
                        LoopMode::Level,
                    ),
                    |_, _, _| Ok(PostAction::Continue),
                );
                let _ = ready_tx.send(Ok(()));

                while !stop_thread.load(Ordering::Relaxed) {
                    let _ = display.dispatch_clients(&mut state);
                    let _ = display.flush_clients();
                    let _ = event_loop.dispatch(Some(Duration::from_millis(16)), &mut state);
                }
            })
            .context("spawn Smithay headless Wayland thread")?;

        match ready_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| anyhow::anyhow!("Smithay headless Wayland compositor did not start"))?
        {
            Ok(()) => {}
            Err(msg) => bail!("{msg}"),
        }

        let stop_on_signal = stop.clone();
        let cleanup_path = socket_path.clone();
        Ok(VirtualDisplay {
            runtime_dir,
            socket_name,
            stop,
            thread: Some(thread),
            _on_stop: OnStop::new(move || {
                stop_on_signal.store(true, Ordering::Relaxed);
                let _ = fs::remove_file(&cleanup_path);
            }),
        })
    }

    /// Configures `command` to connect exclusively to this headless Wayland socket.
    pub(crate) fn apply(&self, command: &mut Command) {
        command
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("GDK_BACKEND", "wayland")
            // Keep headless input deterministic and out of the user's desktop IME.
            .env("GTK_IM_MODULE", "gtk-im-context-simple")
            .env_remove("DISPLAY")
            .env_remove("XAUTHORITY")
            .env_remove("WAYLAND_SOCKET");
        if std::env::var_os("GSK_RENDERER").is_none() {
            command.env("GSK_RENDERER", "cairo");
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_file(self.runtime_dir.join(&self.socket_name));
    }
}

/// Non-Linux stub (`OffScreen::of` only starts `VirtualDisplay` on Linux).
#[cfg(not(target_os = "linux"))]
pub(crate) struct VirtualDisplay;

#[cfg(not(target_os = "linux"))]
impl VirtualDisplay {
    pub(crate) fn start(_work: &Path) -> anyhow::Result<VirtualDisplay> {
        bail!("Smithay headless Wayland display is Linux-only")
    }

    pub(crate) fn apply(&self, _command: &mut Command) {}
}

/// Has the system end `command`'s process when this one ends, however it
/// ends.
#[allow(dead_code)]
fn quit_with_this_process(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: the closure only makes an async-signal-safe system call.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nsh-headless-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs at the same time get devices of their own, and one that ended
    /// gives its back.
    #[test]
    fn each_run_takes_a_slot_of_its_own() {
        let dir = temp("slots");
        let first = Slot::take(&dir).unwrap();
        let second = Slot::take(&dir).unwrap();
        assert_eq!((first.number, second.number), (0, 1));
        assert_eq!(first.name("iPhone"), "iPhone");
        assert_eq!(second.name("iPhone"), "iPhone 2");
        drop(first);
        assert_eq!(Slot::take(&dir).unwrap().number, 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_headless_simulator_is_like_the_one_named_else_the_newest_iphone() {
        let device = |udid: &str, name: &str, state: &str| {
            serde_json::json!({
                "udid": udid, "name": name, "state": state, "isAvailable": true,
                "deviceTypeIdentifier": format!("type.{udid}"),
            })
        };
        let list: DeviceList = serde_json::from_value(serde_json::json!({ "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-26-5": [
                device("old", "iPhone 17 Pro", "Booted"),
                device("e", "iPhone 17e", "Shutdown"),
            ],
            "com.apple.CoreSimulator.SimRuntime.iOS-27-0": [
                device("pad", "iPad Pro", "Booted"),
                device("new", "iPhone 18 Pro", "Shutdown"),
            ],
            "com.apple.CoreSimulator.SimRuntime.watchOS-13-0": [
                device("watch", "iPhone Pro watch", "Booted"),
            ],
        }}))
        .unwrap();
        let udid = |wanted| like(&list, wanted).map(|(_, d)| d.udid);
        assert_eq!(udid(None).unwrap(), "new");
        assert_eq!(udid(Some("iPhone 17e")).unwrap(), "e");
        assert_eq!(udid(Some("old")).unwrap(), "old");
        assert!(udid(Some("iPhone 3G")).is_err());
        assert!(like(&list, None).unwrap().0.ends_with("iOS-27-0"));
    }

    #[test]
    fn an_emulator_runs_the_newest_phone_image_for_this_machine() {
        let dir = temp("images");
        assert!(system_image(&dir).is_err());
        for image in [
            format!("android-34/google_apis/{HOST_ABI}"),
            format!("android-36.1/google_apis_playstore/{HOST_ABI}"),
            format!("android-36.1/google_apis/{HOST_ABI}"),
            format!("android-37/android-wear/{HOST_ABI}"),
            "android-38/google_apis/mips".to_owned(),
            format!("android-Baklava/google_apis/{HOST_ABI}"),
        ] {
            fs::create_dir_all(dir.join(image)).unwrap();
        }
        let image = system_image(&dir).unwrap();
        assert_eq!((image.api, image.tag.as_str()), (36, "google_apis"));
        assert_eq!(
            image.path,
            format!("system-images/android-36.1/google_apis/{HOST_ABI}/")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
