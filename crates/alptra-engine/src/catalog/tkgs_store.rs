//! The operator list's carriers and the shapes a TKGS update is stored and compared in.
//! The list and service rows themselves are in `models`.

/// A carrier broadcasting the operator's channel list, and the table's pid. Stored in the database rather than
/// compiled in because the operator moves them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TkgsCarrier {
    pub position: i32,
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
    pub table_pid: u16,
}

impl TkgsCarrier {
    const fn new(position: i32, frequency_mhz: u32, symbol_rate_ksps: u32, polarisation: char, table_pid: u16) -> Self {
        Self { position, frequency_mhz, symbol_rate_ksps, polarisation, table_pid }
    }

    /// Known list carriers, used only when the database holds none (a fresh installation).
    pub const DEFAULTS: [TkgsCarrier; 5] = [
        Self::new(0, 12380, 27500, 'V', 8181),
        Self::new(1, 12423, 27500, 'V', 8181),
        Self::new(2, 12423, 30000, 'H', 8181),
        Self::new(3, 12458, 30000, 'V', 8181),
        Self::new(4, 12559, 27500, 'V', 8181),
    ];
}

/// One genre the broadcast names, and the code the services refer to it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TkgsCategoryRow {
    pub code: u16,
    pub name: String,
}

/// A list already stored, as offered for picking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TkgsStoredList {
    pub position: i32,
    pub list_id: u32,
    pub name: String,
    pub services: i32,
}

/// What one update wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TkgsUpdateReport {
    pub lists: usize,
    pub services: usize,
    pub categories: usize,
    pub scrambled_marked: usize,
}

/// What changed in one operator list since the last reading.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TkgsListChange {
    pub list_id: u32,
    pub name: String,
    pub previous_name: Option<String>,
    pub added_list: bool,
    pub removed_list: bool,
    pub added_channels: Vec<String>,
    pub removed_channels: Vec<String>,
    pub renamed_channels: Vec<String>,
    pub renumbered_channels: Vec<String>,
    pub updated_channels: Vec<String>,
}

impl TkgsListChange {
    pub fn has_changes(&self) -> bool {
        self.added_list
            || self.removed_list
            || self.previous_name.is_some()
            || !self.added_channels.is_empty()
            || !self.removed_channels.is_empty()
            || !self.renamed_channels.is_empty()
            || !self.renumbered_channels.is_empty()
            || !self.updated_channels.is_empty()
    }
}

/// The difference between the stored broadcast and a fresh one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TkgsChangeSet {
    pub lists: Vec<TkgsListChange>,
    pub added_categories: Vec<String>,
    pub removed_categories: Vec<String>,
    pub renamed_categories: Vec<String>,
}

impl TkgsChangeSet {
    pub fn has_changes(&self) -> bool {
        self.lists.iter().any(TkgsListChange::has_changes)
            || !self.added_categories.is_empty()
            || !self.removed_categories.is_empty()
            || !self.renamed_categories.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_detection() {
        let unchanged = TkgsListChange { list_id: 1, name: "L".into(), ..Default::default() };
        assert!(!unchanged.has_changes());
        let set = TkgsChangeSet { lists: vec![unchanged.clone()], ..Default::default() };
        assert!(!set.has_changes());

        let renamed = TkgsListChange { previous_name: Some("Old".into()), ..unchanged.clone() };
        assert!(renamed.has_changes());
        let renumbered = TkgsListChange { renumbered_channels: vec!["A".into()], ..unchanged.clone() };
        assert!(TkgsChangeSet { lists: vec![unchanged.clone(), renumbered], ..Default::default() }.has_changes());
        assert!(TkgsChangeSet { removed_categories: vec!["News".into()], ..Default::default() }.has_changes());
    }

    #[test]
    fn default_carriers() {
        assert_eq!(TkgsCarrier::DEFAULTS.len(), 5);
        assert!(TkgsCarrier::DEFAULTS.iter().enumerate().all(|(i, c)| c.position == i as i32 && c.table_pid == 8181));
        assert_eq!(TkgsCarrier::DEFAULTS[2].polarisation, 'H');
    }
}
