//! Where the daemon and its firmware are: a given folder or `USB_DVBS2_DIR`,
//! the program's own folder, or while developing a `dtv\build` checkout beside a parent folder.

use std::fmt;
use std::path::{Path, PathBuf};

pub const DAEMON_FILE_NAME: &str = if cfg!(windows) { "usb-dvbs2-daemon.exe" } else { "usb-dvbs2-daemon" };
pub const ENVIRONMENT_VARIABLE: &str = "USB_DVBS2_DIR";
const CHECKOUT_NAME: &str = "dtv";

/// Where the program's own files are: beside it, or in `Contents/Resources` of a macOS application bundle.
pub fn program_files() -> PathBuf {
    let folder = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
    bundle_resources(&folder).unwrap_or(folder)
}

/// `Contents/Resources` for a program in `Contents/MacOS`.
fn bundle_resources(program: &Path) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") || program.file_name()? != "MacOS" {
        return None;
    }
    let resources = program.parent()?.join("Resources");
    resources.is_dir().then_some(resources)
}

#[derive(Clone, Debug)]
pub struct NativeLocation {
    pub daemon_directory: PathBuf,
    /// Holds `firmware\`; the daemon runs here.
    pub working_directory: PathBuf,
    pub source: String,
    pub found: bool,
}

impl NativeLocation {
    pub fn daemon_executable(&self) -> PathBuf {
        self.daemon_directory.join(DAEMON_FILE_NAME)
    }

    /// The first path that exists beside the daemon or in the folder above it.
    pub fn find(&self, relative_paths: &[&str]) -> Option<PathBuf> {
        let above = self.daemon_directory.parent();
        for relative in relative_paths {
            for root in [Some(self.daemon_directory.as_path()), above].into_iter().flatten() {
                let path = root.join(relative);
                if path.exists() {
                    return Some(path);
                }
            }
        }
        None
    }

    pub fn locate(given: Option<&Path>, program_directory: Option<&Path>) -> Self {
        let program = program_directory
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)))
            .unwrap_or_default();
        let program = std::path::absolute(&program).unwrap_or(program);
        let mut looked = Vec::new();
        let mut without_firmware = None;

        for (directory, source) in candidates(given, &program) {
            let full = std::path::absolute(&directory).unwrap_or(directory);
            looked.push(full.display().to_string());
            if !full.join(DAEMON_FILE_NAME).is_file() {
                continue;
            }
            if let Some(working) = firmware_folder(&full) {
                return Self { daemon_directory: full, working_directory: working, source, found: true };
            }
            if without_firmware.is_none() {
                without_firmware =
                    Some(Self { daemon_directory: full.clone(), working_directory: full, source, found: true });
            }
        }

        without_firmware.unwrap_or(Self {
            daemon_directory: program.clone(),
            working_directory: program,
            source: looked.join(", "),
            found: false,
        })
    }
}

impl fmt::Display for NativeLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.found {
            write!(
                f,
                "{} (firmware under {}; {})",
                self.daemon_directory.display(),
                self.working_directory.display(),
                self.source
            )
        } else {
            write!(f, "no {DAEMON_FILE_NAME}; looked in {}", self.source)
        }
    }
}

fn firmware_folder(daemon_directory: &Path) -> Option<PathBuf> {
    let above = daemon_directory.parent();
    [
        Some(daemon_directory.to_path_buf()),
        bundle_resources(daemon_directory),
        above.map(Path::to_path_buf),
        above.map(|a| a.join("tuner")),
    ]
        .into_iter()
        .flatten()
        .find(|folder| folder.join("firmware").is_dir())
}

fn candidates(given: Option<&Path>, program: &Path) -> Vec<(PathBuf, String)> {
    let mut list = Vec::new();
    let from_env = std::env::var_os(ENVIRONMENT_VARIABLE).map(PathBuf::from);
    for (folder, source) in
        [(given.map(Path::to_path_buf), "given on the command line"), (from_env, ENVIRONMENT_VARIABLE)]
    {
        let Some(folder) = folder.filter(|f| !f.as_os_str().is_empty()) else { continue };
        list.push((folder.clone(), source.to_owned()));
        list.push((folder.join("build"), source.to_owned()));
    }
    list.push((program.to_path_buf(), "beside the program".into()));
    let mut parent = program.parent();
    while let Some(p) = parent {
        list.push((p.join(CHECKOUT_NAME).join("build"), format!("the native checkout beside {}", p.display())));
        parent = p.parent();
    }
    list
}
