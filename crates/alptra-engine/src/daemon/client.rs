//! Transport to `usb-dvbs2-daemon.exe`.
//!
//! The pipe answers only STATUS; events come on stdout, so the daemon is always started here, never attached to.
//! The pipe is the session: closing it powers the LNB down. A picture needs TUNE (carrier), then CHANNEL (service).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use super::events::{self, DaemonEvent};
use super::options::DaemonOptions;
use super::status::TunerStatus;
use crate::text;
use crate::os::{self, PipeClient, PipeOpen};

const DAEMON_PROCESS_NAME: &str = "usb-dvbs2-daemon";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

type StatusWaiters = Arc<Mutex<VecDeque<SyncSender<Option<TunerStatus>>>>>;

pub struct TunerDaemonClient {
    options: DaemonOptions,
    child: Mutex<Option<Child>>,
    pipe: Arc<PipeClient>,
    write_lock: Mutex<()>,
    waiters: StatusWaiters,
    pipe_reader: Mutex<Option<thread::JoinHandle<()>>>,
}

impl TunerDaemonClient {
    /// Starts the daemon and connects its control pipe. Events arrive on the returned receiver.
    pub fn start(options: DaemonOptions) -> Result<(Self, Receiver<DaemonEvent>)> {
        if !options.executable_path.is_file() {
            bail!("The tuner daemon was not found: {}", options.executable_path.display());
        }
        if !options.working_directory.join("firmware").is_dir() {
            bail!(
                "No firmware directory under '{}'; the daemon would fail cold-init.",
                options.working_directory.display()
            );
        }
        if options.terminate_stale_daemons {
            terminate_running_daemons();
        }

        let mut command = Command::new(&options.executable_path);
        command.current_dir(&options.working_directory).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            // Built by hand: the quoted pipe path must reach argv with both leading backslashes.
            let arguments =
                format!("--udp {} --pipe \"{}\" --profile {}", options.udp_port, options.pipe_path(), options.profile);
            command.raw_arg(arguments).creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(not(windows))]
        command.args(["--udp", &options.udp_port.to_string(), "--pipe", &options.pipe_path(), "--profile", &options.profile]);
        let mut child = command.spawn().context("The tuner daemon could not be started.")?;

        let (events_tx, events_rx) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            pump(stdout, false, events_tx.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            pump(stderr, true, events_tx.clone());
        }

        let pipe = match connect_pipe(&options, &mut child) {
            Ok(pipe) => Arc::new(pipe),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let waiters: StatusWaiters = Arc::default();
        let reader = {
            let pipe = pipe.clone();
            let waiters = waiters.clone();
            thread::Builder::new()
                .name("daemon-pipe".into())
                .spawn(move || read_pipe(&pipe, &waiters, &events_tx))?
        };

        Ok((
            Self {
                options,
                child: Mutex::new(Some(child)),
                pipe,
                write_lock: Mutex::new(()),
                waiters,
                pipe_reader: Mutex::new(Some(reader)),
            },
            events_rx,
        ))
    }

    pub fn options(&self) -> &DaemonOptions {
        &self.options
    }

    pub fn is_running(&self) -> bool {
        self.child
            .lock()
            .ok()
            .and_then(|mut c| c.as_mut().map(|c| matches!(c.try_wait(), Ok(None))))
            .unwrap_or(false)
    }

    /// Through a Ku-band universal LNB; the daemon picks L-band, voltage and tone.
    pub fn tune_rf(&self, rf_mhz: u32, symbol_rate_ksps: u32, polarisation: char, diseqc_port: u32) -> Result<()> {
        let pol = polarisation.to_ascii_uppercase();
        if pol != 'H' && pol != 'V' {
            bail!("Polarisation must be H or V.");
        }
        if !(10700..=12750).contains(&rf_mhz) {
            bail!("A universal LNB covers 10700 to 12750 MHz.");
        }
        if diseqc_port > 4 {
            bail!("DiSEqC 1.0 has ports 1 to 4, or 0 for none.");
        }
        self.send(&format!("TUNE_RF {rf_mhz} {symbol_rate_ksps} {pol} {diseqc_port}"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tune(
        &self,
        frequency_khz: u32,
        symbol_rate_ksps: u32,
        lnb_voltage: u32,
        tone: u32,
        diseqc_port: u32,
        uncommitted_port: u32,
        burst: u32,
        repeat: u32,
    ) -> Result<()> {
        self.send(&format!(
            "TUNE {frequency_khz} {symbol_rate_ksps} {lnb_voltage} {tone} {diseqc_port} {uncommitted_port} {burst} {repeat}"
        ))
    }

    /// 0x1FFF for any unknown pid: the daemon reads it from PAT/PMT.
    pub fn set_channel(&self, ch: &ChannelPids) -> Result<()> {
        self.send(&format!(
            "CHANNEL {} {} {} {} {} {} {}",
            ch.service_id, ch.pmt_pid, ch.video_pid, ch.audio_pid, ch.teletext_pid, ch.ca_system_id, ch.ca_pid
        ))
    }

    /// A service carried beside the watched one; service id 0 empties the slot.
    pub fn set_extra(&self, slot: usize, service_id: u16, pmt_pid: u16, video_pid: u16, audio_pid: u16) -> Result<()> {
        self.send(&format!("EXTRA {slot} {service_id} {pmt_pid} {video_pid} {audio_pid}"))
    }

    pub fn disable_camd(&self) -> Result<()> {
        self.send("CAMD OFF")
    }

    /// The DES key is only used by newcamd and is 28 hex digits.
    pub fn set_camd(&self, protocol: &str, host: &str, port: u16, user: &str, password: &str, des_key: &str) -> Result<()> {
        self.send(&format!("CAMD {protocol} {host} {port} {user} {password} {des_key}"))
    }

    /// Stops receiving and powers the dish down; the daemon stays.
    pub fn stop(&self) -> Result<()> {
        self.send("STOP")
    }

    pub fn status(&self, timeout: Duration) -> Result<TunerStatus> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.waiters.lock().map_err(|_| anyhow!("poisoned"))?.push_back(tx);
        self.send("STATUS")?;
        match rx.recv_timeout(timeout) {
            Ok(Some(status)) => Ok(status),
            Ok(None) => bail!("The daemon pipe closed."),
            Err(_) => bail!("No STATUS reply in time."),
        }
    }

    fn send(&self, command: &str) -> Result<()> {
        let payload = text::encode_command(&format!("{command}\n"));
        let _guard = self.write_lock.lock().map_err(|_| anyhow!("poisoned"))?;
        self.pipe.write_all(&payload).context("The daemon is not connected.")
    }

    /// STOP first so the dish powers down even if QUIT never lands, then QUIT.
    pub fn shutdown(&self) {
        let _ = self.send("STOP");
        let _ = self.send("QUIT");
        self.pipe.cancel();
        if let Some(reader) = self.pipe_reader.lock().ok().and_then(|mut r| r.take()) {
            let _ = reader.join();
        }
        if let Some(mut child) = self.child.lock().ok().and_then(|mut c| c.take()) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
    }
}

impl Drop for TunerDaemonClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ChannelPids {
    pub service_id: u16,
    pub pmt_pid: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
    pub teletext_pid: u16,
    pub ca_system_id: u16,
    pub ca_pid: u16,
}

impl ChannelPids {
    pub fn service(service_id: u16) -> Self {
        Self {
            service_id,
            pmt_pid: 0x1FFF,
            video_pid: 0x1FFF,
            audio_pid: 0x1FFF,
            teletext_pid: 0x1FFF,
            ca_system_id: 0,
            ca_pid: 0x1FFF,
        }
    }
}

/// A daemon left from an earlier session still owns the USB device.
pub fn terminate_running_daemons() -> usize {
    os::processes_named(DAEMON_PROCESS_NAME)
        .into_iter()
        .filter(|&pid| os::terminate(pid, Duration::from_secs(3)))
        .count()
}

/// The pipe appears after cold-init; a daemon that dies early must not become a full timeout.
fn connect_pipe(options: &DaemonOptions, child: &mut Child) -> Result<PipeClient> {
    let deadline = Instant::now() + options.pipe_wait_timeout;
    let path = options.pipe_path();
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            bail!("The daemon exited with code {} before its pipe appeared.", status.code().unwrap_or(-1));
        }
        match PipeClient::open(&path)? {
            PipeOpen::Opened(pipe) => {
                // The name is fixed and anyone could create it first; talk only to our daemon.
                let server = pipe.server_process_id().unwrap_or(0);
                if server != child.id() {
                    bail!("The pipe '{path}' belongs to another process (pid {server}), not the daemon started here.");
                }
                return Ok(pipe);
            }
            PipeOpen::Busy | PipeOpen::Missing => thread::sleep(Duration::from_millis(200)),
        }
    }
    bail!("Could not connect to the daemon pipe '{path}'.")
}

fn pump(stream: impl Read + Send + 'static, stderr: bool, events: Sender<DaemonEvent>) {
    let _ = thread::Builder::new().name("daemon-out".into()).spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            let text = String::from_utf8_lossy(&line).into_owned();
            let event = if stderr { DaemonEvent::Log(format!("stderr: {text}")) } else { events::parse(&text) };
            if events.send(event).is_err() {
                break;
            }
            line.clear();
        }
    });
}

/// STATUS replies, reassembled into lines. Titles here are Latin-5.
fn read_pipe(pipe: &PipeClient, waiters: &StatusWaiters, events: &Sender<DaemonEvent>) {
    let mut buffer = [0u8; 4096];
    let mut line = Vec::with_capacity(512);
    while let Ok(read) = pipe.read(&mut buffer) {
        if read == 0 {
            break;
        }
        for &b in &buffer[..read] {
            match b {
                b'\n' => {
                    dispatch(&line, waiters, events);
                    line.clear();
                }
                b'\r' => {}
                _ => line.push(b),
            }
        }
    }
    if let Ok(mut pending) = waiters.lock() {
        for waiter in pending.drain(..) {
            let _ = waiter.try_send(None);
        }
    }
}

fn dispatch(bytes: &[u8], waiters: &StatusWaiters, events: &Sender<DaemonEvent>) {
    if bytes.is_empty() {
        return;
    }
    let text = text::decode_dtv(bytes);
    match TunerStatus::parse(&text) {
        Some(status) => {
            if let Some(waiter) = waiters.lock().ok().and_then(|mut w| w.pop_front()) {
                let _ = waiter.try_send(Some(status));
            }
        }
        None => {
            let _ = events.send(DaemonEvent::Log(format!("pipe: {text}")));
        }
    }
}
