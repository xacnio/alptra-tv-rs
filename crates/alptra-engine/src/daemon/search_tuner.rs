//! What a channel search needs from a tuner: the receiver plugged in here, or a SAT>IP server.

use std::time::Duration;

use anyhow::Result;

use super::client::{ChannelPids, TunerDaemonClient};
use super::loopback::Reader;
use super::status::TunerStatus;
use crate::catalog::{tune, Satellite, Transponder};

/// Datagrams a search reader holds before dropping the oldest.
const READER_CAPACITY: usize = 32_768;

pub trait SearchTuner: Send + Sync {
    /// None when this tuner cannot reach the carrier.
    fn tune(&self, satellite: &Satellite, carrier: &Transponder) -> Option<Result<()>>;

    fn status(&self, within: Duration) -> Result<TunerStatus>;

    /// The whole transport stream of the tuned carrier, tables included.
    fn stream(&self) -> Result<Reader>;

    /// True when a zero symbol rate makes the tuner find the carrier and its rate itself.
    fn acquires_blind(&self) -> bool;

    /// Signal level from 0 to 255, locked or not, when the tuner reports one.
    fn level(&self) -> Option<u8> {
        None
    }

    /// Lets the tuner go; the search is over.
    fn release(&self) {}
}

impl SearchTuner for TunerDaemonClient {
    fn tune(&self, satellite: &Satellite, carrier: &Transponder) -> Option<Result<()>> {
        let p = tune::resolve(satellite, carrier)?;
        Some(TunerDaemonClient::tune(
            self,
            p.lband_khz,
            p.symbol_rate_ksps,
            p.lnb_voltage,
            p.tone_khz,
            p.diseqc_port,
            p.diseqc_uncommitted,
            p.tone_burst,
            p.diseqc_repeat,
        ))
    }

    fn status(&self, within: Duration) -> Result<TunerStatus> {
        TunerDaemonClient::status(self, within)
    }

    /// Service zero with every pid unknown lifts the mirror's filter.
    fn stream(&self) -> Result<Reader> {
        let reader = Reader::open(self.options().mirror_udp_port(), READER_CAPACITY)?;
        self.set_channel(&ChannelPids::service(0))?;
        Ok(reader)
    }

    fn acquires_blind(&self) -> bool {
        true
    }
}
