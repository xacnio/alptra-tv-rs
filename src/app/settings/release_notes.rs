//! Minor releases between feature releases, a line or two each, newest first. A release without lines, or not
//! listed, shows GENERIC, so the running version always has an entry. Each line is a text key; read by the tour.

/// A release after the feature release, and its changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseNote {
    pub version: &'static str,
    pub changes: &'static [&'static str],
}

pub const GENERIC: &str = "Bug fixes and improvements.";

pub const ALL: &[ReleaseNote] = &[
    ReleaseNote {
        version: "2.0.6",
        changes: &["The app no longer freezes when one of its windows closes."],
    },
    ReleaseNote {
        version: "2.0.5",
        changes: &[
            "Channels open on a network receiver when the PC has no receiver of its own.",
            "TKGS over a network receiver now reads the full list.",
            "\"Check for TKGS updates\" works with network receivers and shows progress.",
            "Fixed a crash after a TKGS check.",
        ],
    },
    ReleaseNote {
        version: "2.0.4",
        changes: &[
            "Network receivers: the guide of every channel on the carrier, days ahead, comes from the receiver sending the picture.",
            "A channel from a network receiver shows the signal, quality, bitrates and picture size.",
            "A channel on a paired device no longer fails while the receiver starts up.",
        ],
    },
    ReleaseNote {
        version: "2.0.3",
        changes: &[
            "Network receivers: a PC with no receiver of its own searches for channels, sweeps blind and reads TKGS on a paired device's receiver or a SAT>IP server, and keeps its own channel list.",
            "Every device shows its own satellite list; a paired device's list no longer stands in for it.",
        ],
    },
    ReleaseNote {
        version: "1.5.13",
        changes: &[
            "Started with Windows, the program waits in the notification area without opening the last channel, so nothing plays at sign-in; the channel opens when you bring the window back.",
        ],
    },
    ReleaseNote {
        version: "1.5.12",
        changes: &[
            "Sync: a YouTube playlist channel goes on from where you left it on your other devices; its place, mode and hidden videos come with sync.",
            "The first sync after this update takes your other devices' places instead of sending this computer's old one back.",
            "A playlist channel left paused no longer writes its old place over the one another device sent.",
        ],
    },
    ReleaseNote {
        version: "1.5.11",
        changes: &[
            "A reset, even a factory reset, concerns this computer only: sync no longer sends what it emptied to your other devices, and a factory reset also signs sync out.",
            "Sync: a computer with no satellite channels no longer replaces the other devices' satellite lists with an empty one.",
        ],
    },
    ReleaseNote {
        version: "1.5.10",
        changes: &[
            "Two new settings, on by default and synced with the Android app: use the internet source when no receiver is plugged in, and go over the internet when the dish fails.",
            "Started again while it sits in the notification area, the program brings its window back.",
        ],
    },
    ReleaseNote {
        version: "1.5.9",
        changes: &[
            "An installer, alongside the portable zip, for x64 and ARM64; the installed version updates itself from Settings, Updates.",
            "When YouTube answers slowly, a YouTube channel says so instead of looking stuck.",
            "The program has its own icon in Explorer and in shortcuts.",
        ],
    },
    ReleaseNote {
        version: "1.5.7",
        changes: &[
            "Donations go through Buy Me a Coffee: one button, and the payment happens on its own page.",
        ],
    },
    ReleaseNote {
        version: "1.4.13",
        changes: &[
            "YouTube videos whose 720p and 1080p come only as a single file (AI-upscaled) open and seek to any point instead of standing still.",
            "The window no longer freezes for a moment just after it opens and while the first channel starts.",
            "A YouTube channel no longer holds up the window while it prepares its better picture.",
            "Settings, What's new lists every release since 1.4.0, each with what it changed.",
        ],
    },
    ReleaseNote {
        version: "1.4.12",
        changes: &[
            "Your Discord activity shows an Alptra TV button for others; Pro members can hide it.",
            "An emptied Discord application ID uses Alptra TV's own again instead of turning the activity off.",
        ],
    },
    ReleaseNote {
        version: "1.4.11",
        changes: &[
            "Film channels show the next film in the picture's corner for its last seconds, as YouTube channels do.",
            "When a film ends, the next one starts from its beginning, with the last frame held on screen meanwhile.",
            "The left and right keys seek in films, episodes and film channels.",
            "A film channel opened right after a YouTube channel starts instead of stopping as paused.",
            "The time under the picture keeps still as its digits change, and the skip buttons say 10.",
        ],
    },
    ReleaseNote {
        version: "1.4.10",
        changes: &[
            "The order box in a film channel's settings leaves room to type.",
        ],
    },
    ReleaseNote {
        version: "1.4.9",
        changes: &[
            "Fixed a crash that could come while bitmap (DVB) subtitles were on screen.",
        ],
    },
    ReleaseNote {
        version: "1.4.8",
        changes: &[
            "Where a guide lists programmes that overlap, the one that started last is shown as on air.",
        ],
    },
    ReleaseNote {
        version: "1.4.7",
        changes: &[
            "A YouTube video that will not seek to its time no longer starts over, and a SponsorBlock skip no longer sends it back.",
            "A film no longer keeps the previous channel's guide under it.",
        ],
    },
    ReleaseNote {
        version: "1.4.6",
        changes: &[
            "Fixed a crash of the receiver service.",
        ],
    },
    ReleaseNote {
        version: "1.4.5",
        changes: &[
            "Fixed crashes that could come after a page or the window was closed.",
        ],
    },
    ReleaseNote {
        version: "1.4.4",
        changes: &[
            "Your Pro plan is marked, plans a lifetime licence covers cannot be bought again, and changing plans asks you to cancel the old one first.",
        ],
    },
    ReleaseNote {
        version: "1.4.3",
        changes: &[
            "Pro no longer turns itself off a while after the program starts.",
        ],
    },
    ReleaseNote {
        version: "1.4.2",
        changes: &[
            "Pro stays on while the Microsoft Store renews its licence, and the controls under the picture fit a narrow window.",
        ],
    },
    ReleaseNote {
        version: "1.4.1",
        changes: &[
            "Pro plans are read from the Microsoft Store, with the Store's own prices.",
        ],
    },
];

/// The program version's first three parts.
pub fn running_version() -> String {
    let version = env!("CARGO_PKG_VERSION").split(['+', '-']).next().unwrap_or_default();
    version.split('.').take(3).collect::<Vec<_>>().join(".")
}

/// Orders versions by their first three numbers; non-numeric parts count as 0.
pub fn compare(left: &str, right: &str) -> std::cmp::Ordering {
    fn parts(text: &str) -> [i32; 3] {
        let mut out = [0; 3];
        for (slot, part) in out.iter_mut().zip(text.split(['.', '+', '-'])) {
            *slot = part.parse().unwrap_or(0);
        }
        out
    }
    parts(left).cmp(&parts(right))
}

/// Releases after `feature` up to `running`, newest first; always includes `running` when it is newer.
pub fn since(feature: &str, running: &'static str) -> Vec<ReleaseNote> {
    let mut notes: Vec<ReleaseNote> = ALL
        .iter()
        .filter(|note| compare(note.version, feature).is_gt() && compare(note.version, running).is_le())
        .copied()
        .collect();
    if compare(running, feature).is_gt() && notes.iter().all(|note| note.version != running) {
        notes.insert(0, ReleaseNote { version: running, changes: &[] });
    }
    notes
}

/// The releases after `older` and before `newer`, newest first.
pub fn between(older: &str, newer: &str) -> Vec<ReleaseNote> {
    ALL.iter()
        .filter(|note| compare(note.version, older).is_gt() && compare(note.version, newer).is_lt())
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_notes_compare_reads_three_numbers() {
        use std::cmp::Ordering::*;
        assert_eq!(compare("1.5.10", "1.5.9"), Greater);
        assert_eq!(compare("1.5", "1.5.0"), Equal);
        assert_eq!(compare("1.5.0-beta", "1.5.0"), Equal);
        assert_eq!(compare("1.4.13+abc", "1.5.0"), Less);
    }

    #[test]
    fn release_notes_since_adds_the_running_version() {
        let notes = since("1.5.0", "1.5.14");
        assert_eq!(notes[0], ReleaseNote { version: "1.5.14", changes: &[] });
        assert_eq!(notes[1].version, "1.5.13");
        assert_eq!(notes.last().unwrap().version, "1.5.7");
        assert!(since("1.5.0", "1.5.0").is_empty());
        assert_eq!(since("1.5.0", "1.5.12")[0].version, "1.5.12");
    }

    #[test]
    fn release_notes_between_leaves_out_both_ends() {
        let versions: Vec<_> = between("1.4.10", "1.4.13").iter().map(|note| note.version).collect();
        assert_eq!(versions, ["1.4.12", "1.4.11"]);
    }

    #[test]
    fn release_notes_are_newest_first() {
        assert!(ALL.windows(2).all(|pair| compare(pair[0].version, pair[1].version).is_gt()));
    }

    #[test]
    fn release_notes_running_version_has_three_parts() {
        assert_eq!(running_version().split('.').count(), 3);
    }
}
