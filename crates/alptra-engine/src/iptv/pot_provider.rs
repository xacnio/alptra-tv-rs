//! Proof-of-origin tokens for yt-dlp, from BgUtils POT Provider (github.com/Brainicism/bgutil-ytdlp-pot-provider).
//! Signed in, YouTube binds a video's streams to such a token and refuses addresses without one (403).
//! A Node.js server (built in the data folder with Node's npm) serves tokens on loopback to a yt-dlp plugin.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use anyhow::Result;

use super::models::IptvError;
use super::yt_dlp::{
    self, check_cancel, hidden_command, kill_tree_pid, process_alive, run_captured, sleep_unless, try_delete,
    Cancelled, LogFn, Waited,
};

pub const VERSION: &str = "2.0.0";
pub const ENABLED_SETTING_KEY: &str = "youtube_pot_provider";
pub const PORT: u16 = 4416;

const SOURCE_ARCHIVE: &str = "https://github.com/Brainicism/bgutil-ytdlp-pot-provider/archive/refs/tags/2.0.0.zip";
const PLUGIN_ARCHIVE: &str =
    "https://github.com/Brainicism/bgutil-ytdlp-pot-provider/releases/download/2.0.0/bgutil-ytdlp-pot-provider.zip";
const STAMP_FILE: &str = "alptra-version.txt";

/// What the provider is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PotProviderState {
    /// Node.js, which it runs on, is not on this computer.
    NoNode,
    NotInstalled,
    Installing,
    Stopped,
    Starting,
    Running,
    Failed,
}

/// The server this application runs: one it started, or one a previous run left behind.
struct Server {
    id: u64,
    pid: u32,
    exited: Arc<AtomicBool>,
}

type Listener = Arc<dyn Fn() + Send + Sync>;

static GATE: Mutex<()> = Mutex::new(());
static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static NEXT_SERVER: AtomicU64 = AtomicU64::new(1);
static STATE: Mutex<PotProviderState> = Mutex::new(PotProviderState::Stopped);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);
static DIRECTORY: RwLock<Option<PathBuf>> = RwLock::new(None);
static ENABLED: AtomicBool = AtomicBool::new(true);
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// The folder it is installed under, in the data folder; nothing is done while it is not set.
pub fn directory() -> Option<PathBuf> {
    DIRECTORY.read().unwrap_or_else(|e| e.into_inner()).clone().filter(|d| !d.as_os_str().is_empty())
}

pub fn set_directory(folder: Option<PathBuf>) {
    *DIRECTORY.write().unwrap_or_else(|e| e.into_inner()) = folder;
}

/// `tools` in the data folder, where the application installs it.
pub fn default_directory() -> PathBuf {
    crate::data_folder::root().join("tools")
}

/// Whether it is to be used at all, as the settings say.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

pub fn set_enabled(value: bool) {
    ENABLED.store(value, Ordering::SeqCst);
}

/// Called, on whichever thread changed it, when the state changes.
pub fn on_state_changed(listener: impl Fn() + Send + Sync + 'static) {
    LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::new(listener));
}

fn home() -> PathBuf {
    directory().unwrap_or_default().join("bgutil-pot")
}

fn server_directory() -> PathBuf {
    home().join("server")
}

/// The server's process id, kept beside it, so a server from a run that ended badly is found and stopped.
fn pid_file() -> PathBuf {
    server_directory().join(".alptra-pot.pid")
}

/// The folder yt-dlp is given with --plugin-dirs.
pub fn plugin_directory() -> PathBuf {
    home().join("yt-dlp-plugins")
}

fn raw_state() -> PotProviderState {
    *STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn state() -> PotProviderState {
    let state = raw_state();
    if matches!(
        state,
        PotProviderState::Installing | PotProviderState::Starting | PotProviderState::Running | PotProviderState::Failed
    ) {
        return state;
    }
    if find_node().is_none() {
        return PotProviderState::NoNode;
    }
    if is_installed() {
        PotProviderState::Stopped
    } else {
        PotProviderState::NotInstalled
    }
}

/// What went wrong last, for the settings page.
pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_last_error(error: Option<String>) {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = error;
}

/// yt-dlp is to be given the plugin: it is installed, wanted, and its server answers.
pub fn ready() -> bool {
    enabled() && raw_state() == PotProviderState::Running
}

pub fn is_installed() -> bool {
    if directory().is_none() {
        return false;
    }
    let home = home();
    server_directory().join("build").join("main.js").is_file()
        && plugin_directory().join("bgutil-ytdlp-pot-provider.zip").is_file()
        && fs::read_to_string(home.join(STAMP_FILE)).is_ok_and(|stamp| stamp.trim() == VERSION)
}

/// node: on PATH, or where its installer and nvm for Windows put it.
pub fn find_node() -> Option<PathBuf> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if cfg!(windows) {
        folders.push(PathBuf::from(std::env::var("ProgramFiles").unwrap_or_default()).join("nodejs"));
        folders.push(PathBuf::from(std::env::var("NVM_SYMLINK").unwrap_or_default()));
        folders.push(PathBuf::from(r"C:
vm4w
odejs"));
    }
    folders
        .iter()
        .filter(|f| !f.as_os_str().is_empty())
        .map(|f| PathBuf::from(f.to_string_lossy().trim_matches('"')).join(name))
        .find(|node| node.is_file())
}

fn set_state(state: PotProviderState, error: Option<String>) {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = state;
    if error.is_some() {
        set_last_error(error);
    }
    let listeners: Vec<Listener> = LISTENERS.lock().map(|l| l.clone()).unwrap_or_default();
    for listener in listeners {
        listener();
    }
}

fn say(log: Option<&LogFn>, line: &str) {
    if let Some(log) = log {
        log(line);
    }
}

fn http() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout(Duration::from_secs(5 * 60))
        .user_agent("AlptraTV/1.0")
        .build()
}

/// Fetches the server's source and the plugin, builds the server, and starts it.
/// Err only when cancelled.
pub fn install(log: Option<&LogFn>, cancel: &AtomicBool) -> Result<bool, Cancelled> {
    let Some(directory) = directory() else {
        return Ok(false);
    };
    let Ok(gate) = GATE.try_lock() else {
        return Ok(false);
    };

    let Some(node) = find_node() else {
        set_state(PotProviderState::NoNode, Some("Node.js was not found.".into()));
        return Ok(false);
    };

    stop();
    set_state(PotProviderState::Installing, None);
    set_last_error(None);
    if let Err(e) = install_into(&directory, &node, log, cancel) {
        if e.is::<Cancelled>() {
            return Err(Cancelled);
        }
        let why = match e.downcast_ref::<IptvError>() {
            Some(known) => known.spelled(),
            None => e.to_string(),
        };
        say(log, &format!("pot provider: install failed: {why}"));
        set_state(PotProviderState::Failed, Some(why));
        return Ok(false);
    }
    drop(gate);

    set_state(PotProviderState::Stopped, None);
    start(log, cancel)
}

fn install_into(directory: &Path, node: &Path, log: Option<&LogFn>, cancel: &AtomicBool) -> Result<()> {
    let staging = directory.join("bgutil-pot.new");
    try_delete(&staging);
    fs::create_dir_all(&staging)?;

    say(log, &format!("pot provider: fetching {VERSION}"));
    let agent = http();
    let archive = staging.join("source.zip");
    download(&agent, SOURCE_ARCHIVE, &archive, cancel)?;
    {
        let data = fs::read(&archive)?;
        let root = staging.join("server");
        for entry in yt_dlp::zip_entries(&data)? {
            // bgutil-ytdlp-pot-provider-2.0.0/server/... ; only the server is needed.
            let Some(server) = entry.name.find("/server/") else {
                continue;
            };
            if entry.is_directory() {
                continue;
            }
            let Some(target) = yt_dlp::zip_target(&root, &entry.name[server + "/server/".len()..]) else {
                continue;
            };
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, yt_dlp::zip_read(&data, &entry)?)?;
        }
    }
    fs::remove_file(&archive)?;

    let plugins = staging.join("yt-dlp-plugins");
    fs::create_dir_all(&plugins)?;
    download(&agent, PLUGIN_ARCHIVE, &plugins.join("bgutil-ytdlp-pot-provider.zip"), cancel)?;

    let server_folder = staging.join("server");
    let npm = node.parent().unwrap_or(Path::new("")).join("node_modules").join("npm").join("bin").join("npm-cli.js");
    if !npm.is_file() {
        return Err(IptvError::new("npm was not found beside Node.js.").into());
    }

    say(log, "pot provider: installing its packages");
    let npm = npm.to_string_lossy().into_owned();
    run_node(node, &[&npm, "ci", "--no-audit", "--no-fund"], &server_folder, Duration::from_secs(10 * 60), cancel)?;
    say(log, "pot provider: building");
    let tsc = Path::new("node_modules").join("typescript").join("bin").join("tsc");
    run_node(node, &[&tsc.to_string_lossy()], &server_folder, Duration::from_secs(5 * 60), cancel)?;
    if !server_folder.join("build").join("main.js").is_file() {
        return Err(IptvError::new("The PO token provider did not build.").into());
    }

    fs::write(staging.join(STAMP_FILE), VERSION)?;
    let home = home();
    try_delete(&home);
    fs::rename(&staging, &home)?;
    say(log, &format!("pot provider: {VERSION} installed"));
    Ok(())
}

/// Starts the server where it is installed and wanted, or takes one already answering on the port.
/// Err only when cancelled.
pub fn start(log: Option<&LogFn>, cancel: &AtomicBool) -> Result<bool, Cancelled> {
    if !enabled() || !is_installed() {
        return Ok(false);
    }
    let Some(node) = find_node() else {
        return Ok(false);
    };

    // A server left behind by a run that ended badly: taken over, so this run stops it as its own.
    if ping(cancel)? {
        if let Some(pid) = take_over_left_behind() {
            say(log, &format!("pot provider: taking over the server left behind (pid {pid})"));
            let id = NEXT_SERVER.fetch_add(1, Ordering::SeqCst);
            *SERVER.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Server { id, pid, exited: Arc::new(AtomicBool::new(false)) });
        }
        set_state(PotProviderState::Running, None);
        return Ok(true);
    }

    // One that answers nothing but is still running: killed before a new one starts.
    stop_left_behind(log);
    set_state(PotProviderState::Starting, None);
    match start_server(&node, log, cancel) {
        Ok(true) => Ok(true),
        Ok(false) => {
            stop();
            set_state(PotProviderState::Failed, Some("The PO token server did not start.".into()));
            Ok(false)
        }
        Err(e) if e.is::<Cancelled>() => Err(Cancelled),
        Err(e) => {
            say(log, &format!("pot provider: could not start: {e}"));
            set_state(PotProviderState::Failed, Some(e.to_string()));
            Ok(false)
        }
    }
}

fn start_server(node: &Path, log: Option<&LogFn>, cancel: &AtomicBool) -> Result<bool> {
    let mut command = hidden_command(node);
    command
        .arg(Path::new("build").join("main.js"))
        .arg("--port")
        .arg(PORT.to_string())
        .current_dir(server_directory())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    keep_with_this_application(&child);
    let pid = child.id();
    write_pid(pid);

    // Its own lines carry the tokens it makes; those stay out of the log.
    if let Some(out) = child.stdout.take() {
        let log = log.cloned();
        lines(out, move |line| {
            if line.starts_with("Started") {
                say(log.as_ref(), &format!("pot provider: {line}"));
            }
        });
    }
    if let Some(err) = child.stderr.take() {
        let log = log.cloned();
        lines(err, move |line| {
            if !line.contains("oken") {
                say(log.as_ref(), &format!("pot provider: {line}"));
            }
        });
    }

    let id = NEXT_SERVER.fetch_add(1, Ordering::SeqCst);
    let exited = Arc::new(AtomicBool::new(false));
    *SERVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Server { id, pid, exited: exited.clone() });
    {
        let log = log.cloned();
        let exited = exited.clone();
        thread::spawn(move || {
            let _ = child.wait();
            exited.store(true, Ordering::SeqCst);
            {
                let mut server = SERVER.lock().unwrap_or_else(|e| e.into_inner());
                if server.as_ref().is_none_or(|s| s.id != id) {
                    return;
                }
                *server = None;
            }
            say(log.as_ref(), "pot provider: the server stopped");
            set_state(PotProviderState::Stopped, None);
        });
    }

    for _ in 0..40 {
        if !sleep_unless(Duration::from_millis(250), &[cancel]) {
            return Err(Cancelled.into());
        }
        if exited.load(Ordering::SeqCst) {
            break;
        }
        if ping(cancel)? {
            set_state(PotProviderState::Running, None);
            return Ok(true);
        }
    }
    Ok(false)
}

fn lines(pipe: impl Read + Send + 'static, each: impl Fn(&str) + Send + 'static) {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            let Ok(line) = line else {
                break;
            };
            if !line.is_empty() {
                each(&line);
            }
        }
    });
}

/// Stops the server this application started.
pub fn stop() {
    let server = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(server) = server {
        if !server.exited.load(Ordering::SeqCst) {
            kill_tree_pid(server.pid);
        }
    }
    forget_pid();
    if matches!(raw_state(), PotProviderState::Running | PotProviderState::Starting) {
        set_state(PotProviderState::Stopped, None);
    }
}

/// The server a previous run started and left running, where it is still there.
fn take_over_left_behind() -> Option<u32> {
    let pid = read_pid()?;
    if process_alive(pid) {
        Some(pid)
    } else {
        // Gone: nothing to take over.
        forget_pid();
        None
    }
}

/// A server of ours that is running but answering nothing: stopped, so a new one can have the port.
fn stop_left_behind(log: Option<&LogFn>) {
    let Some(pid) = take_over_left_behind() else {
        return;
    };
    say(log, &format!("pot provider: stopping the server left behind (pid {pid})"));
    kill_tree_pid(pid);
    forget_pid();
}

fn read_pid() -> Option<u32> {
    fs::read_to_string(pid_file()).ok()?.trim().parse().ok().filter(|&pid| pid > 0)
}

fn write_pid(pid: u32) {
    let _ = fs::write(pid_file(), pid.to_string());
}

fn forget_pid() {
    let _ = fs::remove_file(pid_file());
}

/// The server dies with this application however it ends: put in a job that is killed when its last
/// handle, this application's, closes.
#[cfg(windows)]
fn keep_with_this_application(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *const std::ffi::c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const std::ffi::c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    }

    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;
    static JOB: Mutex<isize> = Mutex::new(0);

    let mut job = JOB.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        if *job == 0 {
            let created = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if created == 0 {
                return;
            }
            let mut limits = ExtendedLimits::default();
            limits.basic.limit_flags = KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                created,
                EXTENDED_LIMIT_INFORMATION,
                &limits as *const ExtendedLimits as *const std::ffi::c_void,
                std::mem::size_of::<ExtendedLimits>() as u32,
            );
            *job = created;
        }
        // Without the job the window's own stop still applies.
        AssignProcessToJobObject(*job, child.as_raw_handle() as isize);
    }
}

#[cfg(not(windows))]
fn keep_with_this_application(_child: &std::process::Child) {}

/// The arguments yt-dlp is given while the provider is ready: its plugin, and tokens fetched every time.
pub fn yt_dlp_arguments() -> Vec<String> {
    if !ready() {
        return Vec::new();
    }
    vec![
        "--plugin-dirs".into(),
        plugin_directory().to_string_lossy().into_owned(),
        "--extractor-args".into(),
        "youtube:fetch_pot=always".into(),
        "--extractor-args".into(),
        format!("youtubepot-bgutilhttp:base_url=http://127.0.0.1:{PORT}"),
    ]
}

fn ping(cancel: &AtomicBool) -> Result<bool, Cancelled> {
    if cancel.load(Ordering::SeqCst) {
        return Err(Cancelled);
    }
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(1)).user_agent("AlptraTV/1.0").build();
    let answered = match agent.get(&format!("http://127.0.0.1:{PORT}/ping")).call() {
        Ok(response) => response.into_string().is_ok_and(|body| body.contains("server_uptime")),
        Err(_) => false,
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(Cancelled);
    }
    Ok(answered)
}

fn download(agent: &ureq::Agent, url: &str, file: &Path, cancel: &AtomicBool) -> Result<()> {
    check_cancel(cancel)?;
    let response = match agent.get(url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) => {
            let detail = format!("HTTP {code} for {url}");
            return Err(IptvError::with_detail("The PO token provider could not be downloaded.", detail).into());
        }
        Err(e) => return Err(e.into()),
    };
    yt_dlp::copy_to_file(response.into_reader(), file, cancel)
}

fn run_node(node: &Path, arguments: &[&str], folder: &Path, timeout: Duration, cancel: &AtomicBool) -> Result<()> {
    let mut command = hidden_command(node);
    command.args(arguments).current_dir(folder);
    // npm runs its own scripts through node, which must be found the same way.
    let path = format!(
        "{};{}",
        node.parent().unwrap_or(Path::new("")).display(),
        std::env::var("PATH").unwrap_or_default()
    );
    command.env("PATH", path);

    match run_captured(&mut command, timeout, &[cancel])? {
        Waited::Cancelled => Err(Cancelled.into()),
        Waited::TimedOut => {
            Err(IptvError::with_detail("The PO token provider could not be built.", "it took too long").into())
        }
        Waited::Exited { code, stdout, stderr } if code != 0 => {
            let said = format!("{stderr}\n{stdout}");
            let last = said
                .trim()
                .split('\n')
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("exit code {code}"));
            Err(IptvError::with_detail("The PO token provider could not be built.", last).into())
        }
        Waited::Exited { .. } => Ok(()),
    }
}

