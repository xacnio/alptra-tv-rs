//! Only one program may drive the receiver: another copy of this app, or the native one.

use crate::os::{self, NamedMutex};

/// Machine-wide, and shared with earlier versions so they exclude each other too.
const MUTEX_NAME: &str = r"Global\AlptraDtvTunerOwner";
const NATIVE_APPLICATION_PROCESS: &str = "Alptra-DTV";

pub struct TunerOwnership {
    _mutex: NamedMutex,
}

impl TunerOwnership {
    /// Takes the receiver, or the reason it cannot be taken, meant for the user.
    pub fn try_acquire() -> Result<Self, String> {
        // A copy acting as a device without a receiver never takes this one's (see receiver::probe).
        if std::env::var_os("ALPTRA_TV_NO_RECEIVER").is_some_and(|v| !v.is_empty()) {
            return Err("No receiver on this device.".into());
        }
        if !os::processes_named(NATIVE_APPLICATION_PROCESS).is_empty() {
            return Err(
                "The receiver is in use by Alptra DTV (the native application). Close it and try again.".into()
            );
        }
        match NamedMutex::try_acquire(MUTEX_NAME) {
            Ok(Some(mutex)) => Ok(Self { _mutex: mutex }),
            Ok(None) => Err("Another copy of Alptra TV already has the receiver.".into()),
            Err(e) => Err(e.to_string()),
        }
    }
}
