//! Run the published VIrage package and keep its results in the launcher folder.

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::{self, Config, GAME_EXE},
    settings::{self, DEFAULT, SETTINGS, Values},
};

// Revisit the pin for 0.7.3 when VIrage-bench/VIrage#112 lands.
const VERSION: &str = "0.7.2";
const PACKAGE: &str = "virage-v0.7.2-win-x64";
const URL: &str =
    "https://github.com/VIrage-bench/VIrage/releases/download/v0.7.2/virage-v0.7.2-win-x64.zip";
const SHA256: &str = "f460b2c2f6192d60245040e6ea99ec708b5ce478471a0e466d0d54da227108f5";
const DOWNLOAD_LIMIT: u64 = 256 * 1024 * 1024;
pub const TRACKS: &[&str] = &[
    "virage-reference",
    "atlantic",
    "atlantic-day-night",
    "abismo-key-road",
    "vice-city-downtown-1",
    "atlantic-coast",
    "port-gellhorn-road",
    "jason-house",
    "fast-drive",
    "emerald-spring",
];
/// Settings shown with each run, read from the run's settings and environment.
const SNAPSHOT: &[&str] = &[
    "resolution",
    "upscaler",
    "upscaler_mode",
    "texture_detail",
    "frame_generation",
    "frame_rate",
    "frame_pacing",
    "reflex",
    "frame_generator",
    "hdr",
];

#[derive(Default)]
pub struct Control {
    pub active: AtomicBool,
    pub cancel: AtomicBool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    track: String,
    repeats: u8,
    warmup: bool,
    uncapped: bool,
    variants: Vec<Variant>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Variant {
    resolution: String,
    profile: String,
    upscaler: String,
    upscaler_mode: String,
    texture_detail: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    batch: String,
    variant: usize,
    repeat: u8,
    warmup: bool,
    warmed: bool,
    started: u64,
    duration: Option<u64>,
    track: String,
    status: String,
    message: Option<String>,
    settings: Values,
    vodka: String,
    virage: String,
    adapter: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Summary {
    fps_mean: f64,
    frametime_p95_ms: f64,
    frametime_p99_ms: f64,
}

#[derive(Deserialize, Serialize)]
struct Pass {
    name: String,
    summary: Option<Summary>,
}

#[derive(Deserialize)]
struct Track {
    sha256: String,
}

#[derive(Deserialize)]
struct Outcome {
    status: String,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Report {
    track: Option<Track>,
    summary: Option<Summary>,
    #[serde(default)]
    passes: Vec<Pass>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    id: String,
    #[serde(flatten)]
    meta: Metadata,
    track_hash: Option<String>,
    summary: Option<Summary>,
    passes: Vec<Pass>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    active: bool,
    virage_installed: bool,
    downloading: bool,
    virage_version: &'static str,
    runs: Vec<Entry>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn directories(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_metadata(dir: &Path, meta: &Metadata) -> Result<()> {
    let mut json = serde_json::to_vec_pretty(meta)?;
    json.push(b'\n');
    settings::atomic_write(&dir.join("vodka.json"), &json)
}

fn report<T: serde::de::DeserializeOwned>(dir: &Path) -> Option<T> {
    directories(dir)
        .into_iter()
        .find_map(|path| read_json(&path.join("run.json")))
}

pub fn overview(base: &Path, control: &Control) -> Overview {
    let active = control.active.load(Ordering::Acquire);
    let mut runs: Vec<_> = directories(&base.join("benchmarks"))
        .into_iter()
        .filter_map(|path| {
            let mut meta: Metadata = read_json(&path.join("vodka.json"))?;
            let saved = report::<Report>(&path);
            if !active && meta.status == "running" {
                meta.status = "interrupted".to_owned();
            }
            let id = path.file_name()?.to_str()?.to_owned();
            let (track_hash, summary, passes) = saved.map_or((None, None, Vec::new()), |report| {
                (
                    report.track.map(|track| track.sha256),
                    report.summary,
                    report.passes,
                )
            });
            Some(Entry {
                id,
                meta,
                track_hash,
                summary,
                passes,
            })
        })
        .collect();
    runs.sort_by(|a, b| (&b.meta.started, &b.id).cmp(&(&a.meta.started, &a.id)));
    let virage_installed = complete(&base.join("benchmark-tools").join(PACKAGE));
    Overview {
        active,
        virage_installed,
        downloading: active && !virage_installed,
        virage_version: VERSION,
        runs,
    }
}

pub fn run_directory(base: &Path, id: &str) -> Result<PathBuf> {
    let mut parts = Path::new(id).components();
    ensure!(
        matches!(parts.next(), Some(std::path::Component::Normal(name)) if name == id)
            && parts.next().is_none()
            && !id.contains(['/', '\\', ':'])
            && !id.ends_with([' ', '.']),
        "Invalid benchmark run ID"
    );
    let history = base.join("benchmarks");
    let dir = history.join(id);
    for path in [&history, &dir] {
        ensure!(
            crate::mods::metadata(path)?.is_some_and(|m| m.is_dir()),
            "Missing benchmark run"
        );
    }
    ensure!(
        crate::mods::metadata(&dir.join("vodka.json"))?.is_some_and(|m| m.is_file()),
        "Missing benchmark metadata"
    );
    Ok(dir)
}

pub fn delete_run(base: &Path, id: &str, control: &Control) -> Result<()> {
    ensure!(
        !control.active.load(Ordering::Acquire),
        "A benchmark is already running"
    );
    fs::remove_dir_all(run_directory(base, id)?)?;
    Ok(())
}

fn complete(dir: &Path) -> bool {
    dir.join("virage.exe").is_file()
        && dir.join("tools/virage.dll").is_file()
        && dir.join("manifest.json").is_file()
}

fn install(base: &Path, control: &Control) -> Result<Option<PathBuf>> {
    let tools = base.join("benchmark-tools");
    let installed = tools.join(PACKAGE);
    if complete(&installed) {
        return Ok(Some(installed));
    }
    ensure!(
        !installed.exists(),
        "The VIrage installation is incomplete. Remove {} and try again.",
        installed.display()
    );
    if control.cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    fs::create_dir_all(&tools)?;
    let staging = tempfile::tempdir_in(&tools)?;
    let response = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(900))
        .user_agent(format!(
            "VODKA-Launcher/{}",
            crate::updater::CURRENT_VERSION
        ))
        .build()?
        .get(URL)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .context("Downloading VIrage")?;
    let Some(archive) = download(response, control, &tools)? else {
        return Ok(None);
    };
    zip::ZipArchive::new(archive)?.extract(staging.path())?;
    let unpacked = staging.path().join(PACKAGE);
    ensure!(complete(&unpacked), "The VIrage archive is incomplete");
    if control.cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    fs::rename(unpacked, &installed)?;
    Ok(Some(installed))
}

fn download(mut response: impl Read, control: &Control, tools: &Path) -> Result<Option<File>> {
    let mut archive = tempfile::tempfile_in(tools)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    let mut bytes = 0u64;
    loop {
        if control.cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let read = response.read(&mut buffer);
        if control.cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let read = read.context("Downloading VIrage")?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        ensure!(bytes <= DOWNLOAD_LIMIT, "The VIrage archive is too large");
        hash.update(&buffer[..read]);
        archive.write_all(&buffer[..read])?;
    }
    let actual = format!("{:x}", hash.finalize());
    ensure!(
        actual.eq_ignore_ascii_case(SHA256),
        "SHA-256 mismatch for {PACKAGE}. Expected {SHA256}, received {actual}"
    );
    archive.seek(SeekFrom::Start(0))?;
    Ok(Some(archive))
}

/// The run's configuration and the title settings it changes.
fn variant_config(
    base: &Config,
    variant: Option<&Variant>,
    uncapped: bool,
) -> Result<(Config, Values)> {
    let mut config = base.clone();
    // Measure rendered frames only: generated frames would inflate the result.
    let mut changes = Values::from([("frame_generation".to_owned(), "off".to_owned())]);
    if uncapped {
        config.launch.vsync = false;
        changes.insert("frame_pacing".into(), "off".into());
        changes.insert("frame_rate".into(), "unlimited".into());
    }
    if let Some(variant) = variant {
        if variant.resolution != "current" {
            config.launch.resolution = variant.resolution.clone();
        }
        match variant.profile.as_str() {
            "current" => (),
            "series-s" | "series-x" => config.launch.console = variant.profile.clone(),
            _ => anyhow::bail!("Unknown benchmark profile"),
        }
        for (key, value) in [
            ("upscaler", &variant.upscaler),
            ("upscaler_mode", &variant.upscaler_mode),
            ("texture_detail", &variant.texture_detail),
        ] {
            if value != "current" {
                changes.insert(key.to_owned(), value.clone());
            }
        }
    }
    config.validate()?;
    Ok((config, changes))
}

fn env_name(key: &str) -> Option<&'static str> {
    SETTINGS
        .iter()
        .find(|setting| setting.key == key)
        .and_then(|setting| setting.env)
}

/// What the core reads from a setting's launch variable.
fn launch_value(key: &str, value: &str) -> String {
    match key {
        // A numeric cap, 1 to 1000.
        "frame_rate" if value == "unlimited" => "1000".into(),
        // The render scale, not the mode's name.
        "upscaler_mode" => SETTINGS
            .iter()
            .find(|setting| setting.key == key)
            .and_then(|setting| setting.choices.iter().find(|choice| choice.text == value))
            .map_or_else(|| value.to_owned(), |choice| choice.value.to_string()),
        _ => value.to_owned(),
    }
}

fn env_value<'a>(command: &'a Command, name: &str) -> Option<&'a str> {
    command
        .get_envs()
        .find(|(var, _)| var.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value)
        .and_then(OsStr::to_str)
}

/// Copy Play's environment onto the runner, apply the run's settings through
/// their launch variables and return what the run measures.
fn settings_for_run(
    runner: &mut Command,
    play: &Command,
    config: &Config,
    values: &Values,
    overrides: &Values,
) -> Values {
    for (name, value) in play.get_envs() {
        if let Some(value) = value {
            runner.env(name, value);
        } else {
            runner.env_remove(name);
        }
    }
    // Play can request XeSS generation separately from the common multiplier.
    runner.env("LARP_XESS_FG", "0");
    let mut snapshot = Values::from([("profile".into(), config.launch.console.clone())]);
    snapshot.insert(
        "vsync".into(),
        if config.launch.vsync { "on" } else { "off" }.into(),
    );
    for &key in SNAPSHOT {
        let name = env_name(key);
        let mut effective = name
            .and_then(|name| env_value(play, name))
            .or_else(|| values.get(key).map(String::as_str))
            .unwrap_or(DEFAULT)
            .to_owned();
        if let Some(value) = overrides.get(key) {
            effective.clone_from(value);
            if let Some(name) = name {
                runner.env_remove(name);
                if value != DEFAULT {
                    runner.env(name, launch_value(key, value));
                }
            }
        }
        snapshot.insert(key.to_owned(), effective);
    }
    snapshot.insert("dlss_preset".into(), config.launch.dlss_preset.clone());
    snapshot
}

/// Play's core arguments between `--execute` and the title's own arguments.
fn port_args(play: &Command) -> Vec<String> {
    play.get_args()
        .filter_map(OsStr::to_str)
        .skip_while(|arg| *arg != "--execute")
        .skip(1)
        .take_while(|arg| *arg != "--")
        .map(|arg| format!("--arg={arg}"))
        .collect()
}

#[cfg(windows)]
fn supervise(mut command: Command, control: &Control) -> Result<()> {
    use std::{
        mem::size_of_val,
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
    };
    use windows::Win32::{
        Foundation::HANDLE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
            },
        },
    };
    // Keep the whole process tree together: the runner, the core and the game.
    let handle = unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) }?;
    let job = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
    }
    // The packaged runner starts a second process: assign the first before it can.
    command.creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0);
    let mut child = command.spawn().context("Starting VIrage")?;
    if let Err(error) = unsafe { AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle())) } {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("Supervising the VIrage process tree");
    }
    let threads = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }?;
    let _threads = unsafe { OwnedHandle::from_raw_handle(threads.0) };
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    unsafe { Thread32First(threads, &mut entry) }?;
    while entry.th32OwnerProcessID != child.id() {
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        unsafe { Thread32Next(threads, &mut entry) }.context("Finding VIrage's initial thread")?;
    }
    let initial = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) }?;
    let _initial = unsafe { OwnedHandle::from_raw_handle(initial.0) };
    let resumed = unsafe { ResumeThread(initial) };
    ensure!(
        resumed != u32::MAX,
        "Resuming VIrage: {}",
        std::io::Error::last_os_error()
    );
    loop {
        if control.cancel.load(Ordering::Acquire) {
            drop(job);
            child.wait()?;
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "VIrage failed ({status})");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(150));
    }
}

#[cfg(windows)]
fn execute_run(runner: Command, control: &Control, dir: &Path, meta: &mut Metadata) -> Result<()> {
    write_metadata(dir, meta)?;
    let result = supervise(runner, control);
    // Preflight failures can have a reason without complete track or pass data.
    let saved = report::<Outcome>(dir);
    meta.duration = Some(now().saturating_sub(meta.started));
    if control.cancel.load(Ordering::Acquire) {
        meta.status = "cancelled".into();
    } else if let Err(error) = &result {
        meta.status = if saved.as_ref().is_some_and(|r| r.status == "contaminated") {
            "contaminated"
        } else {
            "failed"
        }
        .into();
        let reason = saved.and_then(|r| r.reason);
        meta.message = Some(
            match reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(reason) => format!("{reason} ({error:#})"),
                None => format!("{error:#}"),
            },
        );
    } else if let Some(report) = saved {
        meta.status = match report.status.as_str() {
            "complete" | "contaminated" | "cancelled" => report.status,
            _ => "failed".into(),
        };
        meta.message = report.reason;
    } else {
        meta.status = "failed".into();
        meta.message = Some("VIrage produced no report. See the run's runner-errors.log.".into());
    }
    write_metadata(dir, meta)?;
    if meta.status == "cancelled" {
        return Ok(());
    }
    if result.is_err() || meta.status == "failed" {
        anyhow::bail!("{}", meta.message.as_deref().unwrap_or("VIrage run failed"));
    }
    Ok(())
}

#[cfg(windows)]
pub fn run(base: &Path, config: &Config, request: &Request, control: &Control) -> Result<()> {
    ensure!(
        TRACKS.contains(&request.track.as_str()),
        "Unknown VIrage track"
    );
    ensure!(
        matches!(request.repeats, 1 | 3 | 5) && request.variants.len() <= 3,
        "Invalid benchmark series"
    );
    config.validate()?;
    let variants: Vec<_> = std::iter::once(None)
        .chain(request.variants.iter().map(Some))
        .map(|variant| variant_config(config, variant, request.uncapped))
        .collect::<Result<_>>()?;
    // Ordinary Win32 paths: a verbatim prefix would reach the game's virtual drive.
    let core = std::path::absolute(&config.paths.larp_exe)?;
    let game = std::path::absolute(config.paths.game_dir.join(GAME_EXE))?;
    let data = config::data_dir(&config.paths.data_dir)?;
    let title_settings = settings::read_optional(&settings::path(&data))?;
    let Some(package) = install(base, control)? else {
        return Ok(());
    };
    let track = if matches!(
        request.track.as_str(),
        "virage-reference" | "atlantic" | "atlantic-day-night"
    ) {
        package.join("tracks")
    } else {
        package.join("tracks/zones")
    }
    .join(format!("{}.toml", request.track));
    ensure!(
        track.is_file(),
        "VIrage track is missing: {}",
        track.display()
    );
    let adapter = crate::hardware::detect().gpu;
    let history = base.join("benchmarks");
    fs::create_dir_all(&history)?;
    let scratch = tempfile::tempdir_in(base)?;
    let batch = scratch
        .path()
        .file_name()
        .context("Invalid benchmark series directory")?
        .to_string_lossy()
        .into_owned();
    for (variant, (config, overrides)) in variants.into_iter().enumerate() {
        if control.cancel.load(Ordering::Acquire) {
            break;
        }
        // The run's own copy of the title settings: the player's file is never changed.
        let isolated = scratch.path().join(variant.to_string());
        let ini = settings::path(&isolated);
        settings::atomic_write(&ini, title_settings.as_bytes())?;
        let values = settings::load(&isolated)?;
        let play = crate::process::benchmark_command(config.clone())?;
        // A fixed folder: LARP_MODS_DIR is part of the pipeline warm manifest's
        // identity, so a new path for every run would make the core rebuild
        // every pipeline at startup instead of reusing the previous run's list.
        let mods = base.join("benchmark-mods");
        let mut warmed = false;
        for repeat in u8::from(!request.warmup)..=request.repeats {
            if control.cancel.load(Ordering::Acquire) {
                break;
            }
            fs::create_dir_all(&mods)?;
            clear_leftover_mod(&mods)?;
            let dir = tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(&history)?
                .keep();
            let mut runner = Command::new(package.join("virage.exe"));
            let snapshot = settings_for_run(&mut runner, &play, &config, &values, &overrides);
            runner
                .current_dir(&package)
                .stdin(Stdio::null())
                .stdout(File::create(dir.join("runner.log"))?)
                .stderr(File::create(dir.join("runner-errors.log"))?)
                // VIrage puts virage.dll in this folder for the run, and the core loads it.
                .env("LARP_MODS_DIR", &mods)
                .env_remove("LARP_NO_MODS")
                .env_remove("BENCHMARK_BOOT_FALLBACK")
                .env_remove("VIRAGE_SCOUT")
                .arg("--track")
                .arg(&track)
                .arg("--executable")
                .arg(&core)
                .arg("--game")
                .arg(&game)
                .arg("--title-settings")
                .arg(ini.parent().context("Missing settings directory")?)
                .arg("--runs")
                .arg(&dir)
                .arg("--cache")
                .arg(&config.paths.cache_dir)
                .arg("--mods-dir")
                .arg(&mods)
                .args(["--env-prefix", "LARP_", "--startup-timeout", "900"])
                .args(port_args(&play));
            let mut meta = Metadata {
                batch: batch.clone(),
                variant,
                repeat,
                warmup: repeat == 0,
                warmed,
                started: now(),
                duration: None,
                track: request.track.clone(),
                status: "running".into(),
                message: None,
                settings: snapshot,
                vodka: crate::updater::CURRENT_VERSION.to_owned(),
                virage: VERSION.to_owned(),
                adapter: adapter.clone(),
            };
            execute_run(runner, control, &dir, &mut meta)?;
            if meta.warmup {
                warmed = meta.status == "complete";
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: &Config, _: &Request, _: &Control) -> Result<()> {
    anyhow::bail!("VIrage requires Windows");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn runner_exit_one_is_reported() {
        let control = Control::default();
        let mut command = Command::new("cmd.exe");
        command.args(["/C", "exit", "1"]);
        let error = supervise(command, &control).unwrap_err().to_string();
        assert!(error.contains("1"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn failed_warmup_stops_series_and_records_exit_code() {
        let base = tempfile::tempdir().unwrap();
        let history = base.path().join("benchmarks");
        fs::create_dir(&history).unwrap();
        let control = Control::default();
        let result = (|| -> Result<()> {
            for repeat in 0..=1 {
                let dir = history.join(format!("run-{repeat}"));
                fs::create_dir(&dir)?;
                let mut meta = Metadata {
                    batch: "test".into(),
                    variant: 0,
                    repeat,
                    warmup: repeat == 0,
                    warmed: false,
                    started: now(),
                    duration: None,
                    track: "jason-house".into(),
                    status: "running".into(),
                    message: None,
                    settings: Values::new(),
                    vodka: "test".into(),
                    virage: VERSION.into(),
                    adapter: None,
                };
                let mut runner = Command::new("cmd.exe");
                runner.args(["/C", "exit", "1"]);
                execute_run(runner, &control, &dir, &mut meta)?;
            }
            Ok(())
        })();
        assert!(result.unwrap_err().to_string().contains("1"));
        let history = overview(base.path(), &control);
        assert_eq!(history.runs.len(), 1);
        let warmup = &history.runs[0].meta;
        assert!(warmup.warmup);
        assert_eq!(warmup.status, "failed");
        assert!(warmup.message.as_deref().unwrap().contains("1"));
        assert!(report::<Outcome>(&base.path().join("benchmarks/run-0")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn contaminated_exit_stops_the_series_and_keeps_the_reason() {
        let base = tempfile::tempdir().unwrap();
        let history = base.path().join("benchmarks");
        fs::create_dir(&history).unwrap();
        let control = Control::default();
        let result = (|| -> Result<()> {
            for repeat in 1..=3 {
                let dir = history.join(format!("run-{repeat}"));
                fs::create_dir(&dir)?;
                fs::write(
                    dir.join("runner.cmd"),
                    concat!(
                        "@echo off\r\nmkdir result\r\n",
                        r#"echo {"status":"contaminated","reason":"Background CPU load too high"} >result\run.json"#,
                        "\r\nexit /b 19\r\n",
                    ),
                )?;
                let mut runner = Command::new("cmd.exe");
                runner.current_dir(&dir).args(["/D", "/C", r".\runner.cmd"]);
                let mut meta = Metadata {
                    batch: "test".into(),
                    variant: 0,
                    repeat,
                    warmup: false,
                    warmed: false,
                    started: now(),
                    duration: None,
                    track: "jason-house".into(),
                    status: "running".into(),
                    message: None,
                    settings: Values::new(),
                    vodka: "test".into(),
                    virage: VERSION.into(),
                    adapter: None,
                };
                execute_run(runner, &control, &dir, &mut meta)?;
            }
            Ok(())
        })();
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Background CPU load too high"), "{error}");
        assert!(error.contains("19"), "{error}");
        let history = overview(base.path(), &control);
        assert_eq!(history.runs.len(), 1);
        assert_eq!(history.runs[0].meta.status, "contaminated");
        assert_eq!(
            history.runs[0].meta.message.as_deref(),
            Some(error.as_str())
        );
    }

    #[test]
    fn only_existing_run_directories_can_be_managed() {
        let base = tempfile::tempdir().unwrap();
        let control = Control::default();
        let run = base.path().join("benchmarks/run-1");
        fs::create_dir_all(&run).unwrap();
        for other in [base.path().join("foo"), base.path().join("benchmarks/a/b")] {
            fs::create_dir_all(&other).unwrap();
            fs::write(other.join("vodka.json"), "{}").unwrap();
        }
        for drive in 'A'..='Z' {
            assert!(run_directory(base.path(), &format!(r"{drive}:\x")).is_err());
        }
        for id in ["../foo", "..", "a/b", "", "run-1"] {
            assert!(run_directory(base.path(), id).is_err());
            assert!(delete_run(base.path(), id, &control).is_err());
        }
        fs::write(run.join("vodka.json"), "{}").unwrap();
        for id in [
            "run-1/",
            "run-1/.",
            "run-1.",
            "run-1 ",
            r"run-1\",
            "run-1:stream",
        ] {
            assert!(run_directory(base.path(), id).is_err());
        }
        assert_eq!(run_directory(base.path(), "run-1").unwrap(), run);
        control.active.store(true, Ordering::Release);
        assert!(delete_run(base.path(), "run-1", &control).is_err());
        assert!(run.is_dir());
        control.active.store(false, Ordering::Release);
        delete_run(base.path(), "run-1", &control).unwrap();
        assert!(!run.exists());
    }

    #[test]
    fn installed_package_skips_download() {
        let base = tempfile::tempdir().unwrap();
        let package = base.path().join("benchmark-tools").join(PACKAGE);
        fs::create_dir_all(package.join("tools")).unwrap();
        for file in ["virage.exe", "tools/virage.dll", "manifest.json"] {
            fs::write(package.join(file), []).unwrap();
        }
        let control = Control::default();
        control.active.store(true, Ordering::Release);
        let status = overview(base.path(), &control);
        assert!(status.virage_installed && !status.downloading);
        assert_eq!(install(base.path(), &control).unwrap(), Some(package));
    }

    #[test]
    fn stopping_download_discards_partial_archive() {
        struct StopAfterChunk<'a>(&'a Control);
        impl Read for StopAfterChunk<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(!self.0.cancel.swap(true, Ordering::AcqRel));
                buf[0] = 42;
                Ok(1)
            }
        }
        let base = tempfile::tempdir().unwrap();
        let control = Control::default();
        control.active.store(true, Ordering::Release);
        assert!(overview(base.path(), &control).downloading);
        assert!(
            download(StopAfterChunk(&control), &control, base.path())
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
        assert!(install(base.path(), &control).unwrap().is_none());
        assert!(!overview(base.path(), &control).virage_installed);
    }

    #[cfg(windows)]
    #[test]
    fn explicit_cancellation_is_recorded_separately() {
        let dir = tempfile::tempdir().unwrap();
        let control = Control::default();
        control.cancel.store(true, Ordering::Release);
        let mut meta = Metadata {
            batch: "test".into(),
            variant: 0,
            repeat: 0,
            warmup: true,
            warmed: false,
            started: now(),
            duration: None,
            track: "jason-house".into(),
            status: "running".into(),
            message: None,
            settings: Values::new(),
            vodka: "test".into(),
            virage: VERSION.into(),
            adapter: None,
        };
        let mut runner = Command::new("cmd.exe");
        runner.args(["/C", "exit", "1"]);
        execute_run(runner, &control, dir.path(), &mut meta).unwrap();
        let saved: Metadata = read_json(&dir.path().join("vodka.json")).unwrap();
        assert_eq!(saved.status, "cancelled");
        assert!(saved.message.is_none());
    }

    #[test]
    fn uncapped_runs_use_the_numeric_cap_and_never_generate_frames() {
        let mut base = Config::default();
        base.launch.vsync = true;
        let values = Values::from([("frame_pacing".into(), "on".into())]);
        let (config, overrides) = variant_config(&base, None, true).unwrap();
        assert!(!config.launch.vsync);
        let mut runner = Command::new("virage.exe");
        let snapshot = settings_for_run(
            &mut runner,
            Command::new("vodka.exe").env("LARP_XESS_FG", "3"),
            &config,
            &values,
            &overrides,
        );
        assert_eq!(env_value(&runner, "LARP_XESS_FG"), Some("0"));
        assert_eq!(snapshot["vsync"], "off");
        assert_eq!(snapshot["frame_pacing"], "off");
        assert_eq!(env_value(&runner, "LARP_FRAME_PACING"), Some("off"));
        assert_eq!(snapshot["frame_rate"], "unlimited");
        assert_eq!(snapshot["frame_generation"], "off");
        assert_eq!(env_value(&runner, "LARP_FRAME_RATE"), Some("1000"));
        assert_eq!(env_value(&runner, "LARP_FRAME_GENERATION"), Some("off"));

        let (config, overrides) = variant_config(&base, None, false).unwrap();
        assert!(config.launch.vsync);
        let mut runner = Command::new("virage.exe");
        let snapshot = settings_for_run(
            &mut runner,
            &Command::new("vodka.exe"),
            &config,
            &values,
            &overrides,
        );
        assert_eq!(snapshot["vsync"], "on");
        assert_eq!(snapshot["frame_pacing"], "on");
        assert_eq!(env_value(&runner, "LARP_FRAME_PACING"), None);
        assert_eq!(env_value(&runner, "LARP_FRAME_RATE"), None);
    }

    #[test]
    fn the_core_arguments_reach_virage_without_the_title_arguments() {
        let mut play = Command::new("vodka.exe");
        play.args([
            "run",
            "game.exe",
            "--execute",
            "--console",
            "series-x",
            "--",
            "-skipToIIS",
        ]);
        assert_eq!(port_args(&play), ["--arg=--console", "--arg=series-x"]);
    }

    #[test]
    fn the_upscaler_mode_reaches_the_core_as_its_render_scale() {
        assert_eq!(launch_value("upscaler_mode", "performance"), "0.5");
        assert_eq!(launch_value("upscaler", "dlss"), "dlss");
    }

    #[test]
    fn a_variant_changes_only_what_it_names() {
        let variant = Variant {
            resolution: "current".into(),
            profile: "series-x".into(),
            upscaler: "dlss".into(),
            upscaler_mode: "current".into(),
            texture_detail: "current".into(),
        };
        let (config, overrides) =
            variant_config(&Config::default(), Some(&variant), false).unwrap();
        assert_eq!(config.launch.console, "series-x");
        assert_eq!(overrides.get("upscaler").map(String::as_str), Some("dlss"));
        assert!(!overrides.contains_key("upscaler_mode"));
        assert!(!overrides.contains_key("frame_rate"));
    }
}

/// VIrage refuses a mods folder that still holds its DLL. The core can keep
/// it open for a moment after the previous run's game exits, so wait for it.
fn clear_leftover_mod(mods: &Path) -> Result<()> {
    let dll = mods.join("virage.dll");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match fs::remove_file(&dll) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if std::time::Instant::now() >= deadline => {
                anyhow::bail!("Cannot remove {}: {e}", dll.display())
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
        }
    }
}
