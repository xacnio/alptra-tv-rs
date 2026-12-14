//! A channel as the channel manager lists it: the satellite's and the internet's in one shape.

use std::collections::HashMap;
use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};

use crate::catalog::Channel;
use crate::iptv::IptvChannel;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ChannelSource {
    #[default]
    Satellite,
    Iptv,
}

impl ChannelSource {
    pub const ALL: [ChannelSource; 2] = [Self::Satellite, Self::Iptv];

    pub fn name(self) -> &'static str {
        match self {
            Self::Satellite => "Satellite",
            Self::Iptv => "Iptv",
        }
    }
}

/// What a provider says about the picture in a channel's name or group; a set of flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct QualityTag(pub u32);

impl QualityTag {
    pub const NONE: Self = Self(0);
    pub const SD: Self = Self(1);
    pub const HD: Self = Self(2);
    pub const FULL_HD: Self = Self(4);
    pub const UHD: Self = Self(8);
    pub const HEVC: Self = Self(16);
    pub const RAW: Self = Self(32);
    /// Nothing said: a filter value, for the channels with no word for it.
    pub const UNMARKED: Self = Self(64);

    /// Each flag with its name, as the saved filters write them.
    pub const NAMED: [(Self, &'static str); 7] = [
        (Self::SD, "Sd"),
        (Self::HD, "Hd"),
        (Self::FULL_HD, "FullHd"),
        (Self::UHD, "Uhd"),
        (Self::HEVC, "Hevc"),
        (Self::RAW, "Raw"),
        (Self::UNMARKED, "Unmarked"),
    ];

    pub fn is_none(self) -> bool {
        self.0 == 0
    }

    /// Whether any flag of `other` is set here.
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for QualityTag {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for QualityTag {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl BitAnd for QualityTag {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// Where a satellite channel of the mixed list goes over the internet from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackupState {
    /// An internet channel; the question is not asked of it.
    #[default]
    NotApplicable,
    /// No variant was found.
    None,
    /// The best variant, taken by itself.
    Automatic,
    /// A variant chosen by hand.
    Chosen,
    /// None, chosen by hand.
    ChosenNone,
}

/// The keys a channel is known by across the window and the stores.
pub mod channel_keys {
    pub fn satellite(satellite_id: i32, service_id: u16) -> String {
        format!("sat:{satellite_id}:{service_id}")
    }

    pub fn iptv(source_id: i64, name: &str) -> String {
        format!("iptv:{source_id}:{name}")
    }
}

/// A channel as the channel manager lists it, with everything a filter or a column asks about already worked
/// out, so filtering seventeen thousand of them touches no database.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ManagedChannel {
    pub source: ChannelSource,
    pub key: String,
    pub number: i32,
    pub name: String,
    pub original_name: String,
    pub country: Option<String>,
    pub group: String,
    pub categories: Vec<i32>,
    pub is_radio: bool,
    pub favourite: bool,
    pub hidden: bool,
    pub group_hidden: bool,
    pub scrambled: bool,
    pub ca_system: String,
    pub satellite: String,
    pub frequency_mhz: u32,
    pub polarisation: char,
    pub symbol_rate_ksps: u32,
    pub playlist: String,
    pub quality: QualityTag,
    pub has_guide: bool,
    pub backup: BackupState,
    pub backup_name: String,
    pub match_key: String,
    pub copies: i32,
    /// The stored satellite channel, for the editors; None for an internet one.
    pub satellite_channel: Option<Channel>,
    /// The stored internet channel, for the store; None for a satellite one.
    pub iptv: Option<IptvChannel>,
    /// The lists of one's own the channel is in: list id to its number there.
    pub lists: HashMap<i64, i32>,
    /// Its number in the mixed list, or None when it is not in it: a hidden internet channel, or one that is a
    /// satellite channel's variant.
    pub mixed_number: Option<i32>,
    /// A satellite channel of an operator's list on Automatic: the operator's to place, not the user's.
    pub pinned: bool,
    /// A satellite channel numbered by an operator's list, whose numbers have gaps.
    pub number_gaps: bool,
}

impl ManagedChannel {
    /// "11096 H 30000", or empty for an internet channel.
    pub fn transponder(&self) -> String {
        if self.frequency_mhz == 0 {
            return String::new();
        }
        format!("{} {} {}", self.frequency_mhz, self.polarisation, self.symbol_rate_ksps)
    }

    /// Out of the list the window shows: hidden, or in a hidden group.
    pub fn out_of_list(&self) -> bool {
        self.hidden || self.group_hidden
    }
}

impl fmt::Display for ChannelSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
