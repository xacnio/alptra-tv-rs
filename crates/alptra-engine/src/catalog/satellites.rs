//! The satellites a dish can point at with their Ku band carriers, the native
//! application's catalogue (`app/satellite_catalog.c`) as JSON.

use std::sync::OnceLock;

use serde::Deserialize;

pub const TURKSAT_ORBITAL_TENTHS: i32 = 420;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogTransponder {
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogSatellite {
    pub name: String,
    pub orbital_tenths: i32,
    pub lnb_low_mhz: u32,
    pub lnb_high_mhz: u32,
    pub lnb_switch_mhz: u32,
    pub transponders: Vec<CatalogTransponder>,
}

impl CatalogSatellite {
    /// TKGS is broadcast from Türksat's position only.
    pub fn has_tkgs(&self) -> bool {
        self.orbital_tenths == TURKSAT_ORBITAL_TENTHS
    }

    pub fn position(&self) -> String {
        format_position(self.orbital_tenths)
    }
}

impl std::fmt::Display for CatalogSatellite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}  {}", self.position(), self.name)
    }
}

/// 42.0°E, 7.0°W.
pub fn format_position(orbital_tenths: i32) -> String {
    format!("{:.1}°{}", orbital_tenths.unsigned_abs() as f64 / 10.0, if orbital_tenths < 0 { 'W' } else { 'E' })
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    orbital: i32,
    low: u32,
    high: u32,
    switch: u32,
    transponders: Vec<(u32, u32, String)>,
}

/// East to west, as the native catalogue orders them.
pub fn all() -> &'static [CatalogSatellite] {
    static LOADED: OnceLock<Vec<CatalogSatellite>> = OnceLock::new();
    LOADED.get_or_init(|| {
        let entries: Vec<Entry> = serde_json::from_str(include_str!("satellite-catalog.json")).unwrap_or_default();
        entries
            .into_iter()
            .map(|e| CatalogSatellite {
                name: e.name,
                orbital_tenths: e.orbital,
                lnb_low_mhz: e.low,
                lnb_high_mhz: e.high,
                lnb_switch_mhz: e.switch,
                transponders: e
                    .transponders
                    .into_iter()
                    .map(|(f, s, p)| CatalogTransponder {
                        frequency_mhz: f,
                        symbol_rate_ksps: s,
                        polarisation: p.chars().next().unwrap_or('V'),
                    })
                    .collect(),
            })
            .collect()
    })
}

pub fn at(orbital_tenths: i32) -> Option<&'static CatalogSatellite> {
    all().iter().find(|s| s.orbital_tenths == orbital_tenths)
}

#[cfg(test)]
mod tests {
    #[test]
    fn loads_catalogue() {
        let turksat = super::at(420).expect("Türksat");
        assert!(turksat.has_tkgs());
        assert!(!turksat.transponders.is_empty());
        assert_eq!(super::format_position(-70), "7.0°W");
    }
}
