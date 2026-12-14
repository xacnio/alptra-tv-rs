use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct DaemonOptions {
    pub executable_path: PathBuf,
    /// Must hold `firmware\`: the hardware profile names the blobs by relative path.
    pub working_directory: PathBuf,
    /// The daemon also mirrors the stream to `udp_port + 1`.
    pub udp_port: u16,
    /// Created with a single instance: one control client at a time.
    pub pipe_name: String,
    pub profile: String,
    /// A leftover daemon still owns the USB device.
    pub terminate_stale_daemons: bool,
    pub pipe_wait_timeout: Duration,
}

impl DaemonOptions {
    /// Extra services carried beside the watched one, all off the one locked carrier.
    pub const MAX_EXTRA_SERVICES: usize = 9;

    pub fn new(executable_path: PathBuf, working_directory: PathBuf) -> Self {
        Self {
            executable_path,
            working_directory,
            udp_port: 5560,
            pipe_name: "usb_dvbs2".into(),
            profile: "auto".into(),
            terminate_stale_daemons: true,
            pipe_wait_timeout: Duration::from_secs(20),
        }
    }

    /// A socket in the user's runtime folder.
    #[cfg(unix)]
    pub fn pipe_path(&self) -> String {
        crate::os::runtime_dir().join(format!("{}.sock", self.pipe_name)).to_string_lossy().into_owned()
    }

    /// Two leading backslashes; one short and the daemon dies on CreateNamedPipe.
    #[cfg(windows)]
    pub fn pipe_path(&self) -> String {
        format!(r"\\.\pipe\{}", self.pipe_name)
    }

    pub fn stream_url(&self) -> String {
        format!("udp://@127.0.0.1:{}", self.udp_port)
    }

    /// Loopback unicast reaches one socket only, so diagnostics read the mirror.
    pub fn mirror_udp_port(&self) -> u16 {
        self.udp_port + 1
    }

    pub fn extra_udp_port(&self, slot: usize) -> u16 {
        self.udp_port + 2 * (slot as u16 + 1)
    }

    pub fn extra_stream_url(&self, slot: usize) -> String {
        format!("udp://@127.0.0.1:{}", self.extra_udp_port(slot))
    }
}
