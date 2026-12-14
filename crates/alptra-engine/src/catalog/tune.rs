//! Satellite and transponder to TUNE arguments, as the native `transponder_tune_parameters()`.

use super::models::{Satellite, TuneParameters, Transponder};

const LBAND_MIN_KHZ: u32 = 950_000;
const LBAND_MAX_KHZ: u32 = 2_150_000;

/// None when no oscillator fits or the IF falls outside the L-band window.
pub fn resolve(satellite: &Satellite, transponder: &Transponder) -> Option<TuneParameters> {
    let high_band = satellite.lnb_high_mhz != 0
        && satellite.lnb_switch_mhz != 0
        && transponder.frequency_mhz >= satellite.lnb_switch_mhz;
    let oscillator = if high_band { satellite.lnb_high_mhz } else { satellite.lnb_low_mhz };
    if oscillator == 0 || transponder.frequency_mhz <= oscillator {
        return None;
    }
    let lband = (transponder.frequency_mhz - oscillator).checked_mul(1000)?;
    if !(LBAND_MIN_KHZ..=LBAND_MAX_KHZ).contains(&lband) {
        return None;
    }
    let automatic = if transponder.polarisation.eq_ignore_ascii_case(&'H') { 18 } else { 13 };
    let voltage = match satellite.lnb_power {
        0 => 0,
        13 => 13,
        18 => 18,
        _ => automatic,
    };
    let tone = match satellite.tone_mode {
        1 => 0,
        2 => 22,
        _ if high_band => 22,
        _ => 0,
    };
    Some(TuneParameters {
        lband_khz: lband,
        symbol_rate_ksps: transponder.symbol_rate_ksps,
        lnb_voltage: voltage,
        tone_khz: tone,
        diseqc_port: satellite.diseqc_port,
        diseqc_uncommitted: satellite.diseqc_uncommitted,
        tone_burst: satellite.tone_burst,
        diseqc_repeat: satellite.diseqc_repeat,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::models::TkgsMode;

    fn turksat() -> Satellite {
        Satellite {
            id: 1,
            name: "Türksat".into(),
            orbital_tenths: 420,
            diseqc_port: 0,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            diseqc_uncommitted: 0,
            tone_burst: 0,
            diseqc_repeat: 0,
            tone_mode: 0,
            lnb_power: 1,
            tkgs_mode: TkgsMode::Off,
            selected_tkgs_list: 0,
        }
    }

    #[test]
    fn bands_tone_and_voltage() {
        let t = |f, p| Transponder { satellite_id: 1, position: 0, frequency_mhz: f, symbol_rate_ksps: 27500, polarisation: p };
        let high = resolve(&turksat(), &t(12015, 'H')).unwrap();
        assert_eq!((high.lband_khz, high.tone_khz, high.lnb_voltage), (1_415_000, 22, 18));
        let low = resolve(&turksat(), &t(11053, 'V')).unwrap();
        assert_eq!((low.lband_khz, low.tone_khz, low.lnb_voltage), (1_303_000, 0, 13));
        assert!(resolve(&turksat(), &t(9000, 'V')).is_none());
    }
}
