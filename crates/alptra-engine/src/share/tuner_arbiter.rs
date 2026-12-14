//! Who has the receiver: a pure state machine with no sockets or engine.
//!
//! One carrier at a time. The owner tuned it and holds the main slot (0), the only descrambled one. Others on
//! the same carrier get the main slot for the owner's own service, otherwise an EXTRA slot (wire 1..9, engine
//! 0..8) for a free-to-air service; a scrambled non-main service is `scrambled_busy`. Another carrier is `busy`:
//! nobody is cut off for someone else. When the main slot empties, the earliest remaining viewer takes it over.
//!
//! The server's own player is a viewer like the others (id [`LOCAL_VIEWER`]).

use std::collections::HashMap;
use std::sync::Arc;

use super::share_protocol::EXTRA_SLOTS;

pub const LOCAL_VIEWER: &str = "local";

/// A service as the arbiter needs it: its key, its carrier and whether it is scrambled.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArbiterService {
    pub key: String,
    pub carrier: String,
    pub scrambled: bool,
}

impl ArbiterService {
    pub fn new(key: &str, carrier: &str, scrambled: bool) -> Self {
        Self { key: key.into(), carrier: carrier.into(), scrambled }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunerActionKind {
    /// Lock the service's carrier and make it the main (descrambled) service: TUNE then CHANNEL.
    TuneMain,
    /// The carrier stays; the main service changes: CHANNEL only.
    SetMain,
    /// An EXTRA slot (engine slot 0..8) carries the service.
    SetExtra,
    /// An EXTRA slot is emptied (EXTRA n 0).
    ClearExtra,
    /// Nobody is watching any more: the carrier can go (STOP).
    Stop,
}

/// One command for the receiver. `engine_slot` is 0..8 for the EXTRA ones, -1 otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunerAction {
    pub kind: TunerActionKind,
    pub service: Option<ArbiterService>,
    pub engine_slot: i32,
}

impl TunerAction {
    fn with(kind: TunerActionKind, service: &ArbiterService) -> Self {
        Self { kind, service: Some(service.clone()), engine_slot: -1 }
    }

    fn extra(service: &ArbiterService, engine_slot: i32) -> Self {
        Self { kind: TunerActionKind::SetExtra, service: Some(service.clone()), engine_slot }
    }

    fn clear(engine_slot: i32) -> Self {
        Self { kind: TunerActionKind::ClearExtra, service: None, engine_slot }
    }

    fn stop() -> Self {
        Self { kind: TunerActionKind::Stop, service: None, engine_slot: -1 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchOutcome {
    /// Granted; the decision's slot says where (0 main, 1..9 extra).
    Watching,
    /// Another carrier is in use; the decision's `by` is who has it.
    Busy,
    /// Scrambled, and not the carrier's first service.
    ScrambledBusy,
}

/// A viewer whose slot changed without asking: an owner leaving hands the main slot down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMove {
    pub viewer_id: String,
    pub slot: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArbiterDecision {
    pub outcome: WatchOutcome,
    pub slot: i32,
    pub by: String,
    pub actions: Vec<TunerAction>,
    pub moves: Vec<SlotMove>,
    /// The viewers the server's own player took the receiver from (they get `ended` / `taken`).
    pub taken: Vec<String>,
}

impl ArbiterDecision {
    fn watching(slot: i32, actions: Vec<TunerAction>, moves: Vec<SlotMove>) -> Self {
        Self { outcome: WatchOutcome::Watching, slot, by: String::new(), actions, moves, taken: Vec::new() }
    }

    pub fn refused(outcome: WatchOutcome, by: &str) -> Self {
        Self { outcome, slot: -1, by: by.into(), actions: Vec::new(), moves: Vec::new(), taken: Vec::new() }
    }
}

/// A viewer as the arbiter keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArbiterViewer {
    pub id: String,
    pub name: String,
    pub service: ArbiterService,
    pub slot: i32,
    pub joined: i64,
}

/// Engine slots something else on the server uses (the multi-channel window); never handed out.
pub type SlotReserved = Arc<dyn Fn(i32) -> bool + Send + Sync>;

/// Not thread safe: the server calls it under its own lock.
pub struct TunerArbiter {
    viewers: HashMap<String, ArbiterViewer>,
    clock: i64,
    carrier: Option<String>,
    pub slot_reserved: SlotReserved,
}

impl Default for TunerArbiter {
    fn default() -> Self {
        Self { viewers: HashMap::new(), clock: 0, carrier: None, slot_reserved: Arc::new(|_| false) }
    }
}

impl TunerArbiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn carrier(&self) -> Option<&str> {
        self.carrier.as_deref()
    }

    /// The viewers, earliest first.
    pub fn viewers(&self) -> Vec<ArbiterViewer> {
        let mut all: Vec<ArbiterViewer> = self.viewers.values().cloned().collect();
        all.sort_by_key(|v| v.joined);
        all
    }

    pub fn viewer(&self, id: &str) -> Option<&ArbiterViewer> {
        self.viewers.get(id)
    }

    /// The viewer that owns the carrier: the earliest on the main slot.
    pub fn owner(&self) -> Option<&ArbiterViewer> {
        self.viewers.values().filter(|v| v.slot == 0).min_by_key(|v| v.joined)
    }

    fn others(&self, id: &str) -> Vec<ArbiterViewer> {
        let mut others: Vec<ArbiterViewer> = self.viewers.values().filter(|v| v.id != id).cloned().collect();
        others.sort_by_key(|v| v.joined);
        others
    }

    pub fn request(&mut self, id: &str, name: &str, service: &ArbiterService) -> ArbiterDecision {
        let before = self.viewers.get(id).cloned();
        let others = self.others(id);
        let mut actions = Vec::new();
        let moves = Vec::new();

        // The same service again: nothing changes.
        if let Some(before) = &before {
            if before.service.key == service.key {
                return ArbiterDecision::watching(before.slot, Vec::new(), Vec::new());
            }
        }

        let slot;
        if others.is_empty() {
            // Alone: the carrier is this viewer's. An extra this viewer held goes first.
            if let Some(b) = before.as_ref().filter(|b| b.slot > 0) {
                actions.push(TunerAction::clear(b.slot - 1));
            }
            let same_carrier = self.carrier.as_deref() == Some(service.carrier.as_str());
            actions.push(if before.as_ref().is_some_and(|b| b.slot == 0) && same_carrier {
                TunerAction::with(TunerActionKind::SetMain, service)
            } else {
                TunerAction::with(TunerActionKind::TuneMain, service)
            });
            self.carrier = Some(service.carrier.clone());
            slot = 0;
        } else if self.carrier.as_deref() != Some(service.carrier.as_str()) {
            let by = others.iter().find(|v| v.slot == 0).unwrap_or(&others[0]);
            return ArbiterDecision::refused(WatchOutcome::Busy, &by.name);
        } else {
            let main_holder = others.iter().find(|v| v.slot == 0);
            if main_holder.is_some_and(|m| m.service.key == service.key) {
                // The owner's own service: share the main slot.
                slot = 0;
            } else if main_holder.is_none() {
                // The main slot is free (this viewer held it alone): it may change service.
                slot = 0;
                actions.push(TunerAction::with(TunerActionKind::SetMain, service));
            } else if service.scrambled {
                return ArbiterDecision::refused(WatchOutcome::ScrambledBusy, "");
            }
            // The server's own player reads an EXTRA port itself and a port reaches one socket, so it never shares
            // an extra slot with network viewers (they are fed through their own reader).
            else if let Some(sharing) = others
                .iter()
                .find(|v| v.slot > 0 && v.service.key == service.key && (v.id == LOCAL_VIEWER) == (id == LOCAL_VIEWER))
            {
                slot = sharing.slot;
            } else if let Some(free) = self.free_slot(id) {
                slot = free + 1;
                actions.push(TunerAction::extra(service, free));
            } else {
                let by = main_holder.unwrap_or(&others[0]);
                return ArbiterDecision::refused(WatchOutcome::Busy, &by.name);
            }

            // What this viewer leaves behind.
            if let Some(b) = before.as_ref().filter(|b| b.slot > 0) {
                if b.slot != slot && others.iter().all(|v| v.slot != b.slot) {
                    actions.push(TunerAction::clear(b.slot - 1));
                }
            }
        }

        let joined = match &before {
            Some(b) => b.joined,
            None => self.tick(),
        };
        self.viewers.insert(
            id.into(),
            ArbiterViewer { id: id.into(), name: name.into(), service: service.clone(), slot, joined },
        );
        ArbiterDecision::watching(slot, actions, moves)
    }

    fn tick(&mut self) -> i64 {
        self.clock += 1;
        self.clock
    }

    /// The server's own player asks (rule 3): it may always change channel.
    /// Another carrier: it owns the new one and every other viewer is taken.
    /// The same carrier, another service than the main one: it takes the main
    /// slot; free-to-air viewers there move to extra slots, a scrambled one (or
    /// one with no slot left) is taken. Viewers on extra slots stay.
    pub fn preempt(&mut self, id: &str, name: &str, service: &ArbiterService) -> ArbiterDecision {
        let before = self.viewers.get(id).cloned();
        let others = self.others(id);
        if others.is_empty() || before.as_ref().is_some_and(|b| b.service.key == service.key) {
            return self.request(id, name, service);
        }

        let mut actions = Vec::new();
        let mut moves = Vec::new();
        let mut evicted = Vec::new();

        if self.carrier.as_deref() != Some(service.carrier.as_str()) {
            let joined = before.as_ref().map(|b| b.joined).unwrap_or_else(|| self.tick());
            let mut cleared = Vec::new();
            for slot in others.iter().filter(|v| v.slot > 0).map(|v| v.slot) {
                if !cleared.contains(&slot) {
                    cleared.push(slot);
                    actions.push(TunerAction::clear(slot - 1));
                }
            }
            if let Some(b) = before.as_ref().filter(|b| b.slot > 0) {
                if others.iter().all(|v| v.slot != b.slot) {
                    actions.push(TunerAction::clear(b.slot - 1));
                }
            }
            for other in &others {
                evicted.push(other.id.clone());
                self.viewers.remove(&other.id);
            }
            actions.push(TunerAction::with(TunerActionKind::TuneMain, service));
            self.carrier = Some(service.carrier.clone());
            self.viewers.insert(
                id.into(),
                ArbiterViewer { id: id.into(), name: name.into(), service: service.clone(), slot: 0, joined },
            );
            let mut decision = ArbiterDecision::watching(0, actions, moves);
            decision.taken = evicted;
            return decision;
        }

        let on_main: Vec<ArbiterViewer> = others.iter().filter(|v| v.slot == 0).cloned().collect();
        if on_main.is_empty() {
            return self.request(id, name, service);
        }
        let joined = before.as_ref().map(|b| b.joined).unwrap_or_else(|| self.tick());

        // The main slot is the server's own player's now (descrambled for it).
        if let Some(b) = before.as_ref().filter(|b| b.slot > 0) {
            if others.iter().all(|v| v.slot != b.slot) {
                actions.push(TunerAction::clear(b.slot - 1));
            }
        }
        self.viewers.insert(
            id.into(),
            ArbiterViewer { id: id.into(), name: name.into(), service: service.clone(), slot: 0, joined },
        );
        actions.push(TunerAction::with(TunerActionKind::SetMain, service));

        for viewer in on_main {
            let mut slot = None;
            if !viewer.service.scrambled {
                let sharing = self
                    .viewers()
                    .into_iter()
                    .find(|v| v.id != viewer.id && v.id != LOCAL_VIEWER && v.slot > 0 && v.service.key == viewer.service.key);
                if let Some(sharing) = sharing {
                    slot = Some(sharing.slot);
                } else if let Some(free) = self.free_slot(&viewer.id) {
                    slot = Some(free + 1);
                    actions.push(TunerAction::extra(&viewer.service, free));
                }
            }

            match slot {
                Some(extra) => {
                    moves.push(SlotMove { viewer_id: viewer.id.clone(), slot: extra });
                    self.viewers.insert(viewer.id.clone(), ArbiterViewer { slot: extra, ..viewer });
                }
                None => {
                    self.viewers.remove(&viewer.id);
                    evicted.push(viewer.id);
                }
            }
        }

        let mut decision = ArbiterDecision::watching(0, actions, moves);
        decision.taken = evicted;
        decision
    }

    /// Everyone but the server's own player is taken (a search, the operator's
    /// list or the multi-channel window takes the receiver). Their extra slots
    /// are emptied; the main slot is the taker's business.
    pub fn take_all(&mut self) -> ArbiterDecision {
        let others = self.others(LOCAL_VIEWER);
        let local_slot = self.viewers.get(LOCAL_VIEWER).map(|v| v.slot);
        let mut actions = Vec::new();
        let mut cleared = Vec::new();
        for slot in others.iter().filter(|v| v.slot > 0 && Some(v.slot) != local_slot).map(|v| v.slot) {
            if !cleared.contains(&slot) {
                cleared.push(slot);
                actions.push(TunerAction::clear(slot - 1));
            }
        }
        for other in &others {
            self.viewers.remove(&other.id);
        }
        if self.viewers.is_empty() {
            self.carrier = None;
        }
        let mut decision = ArbiterDecision::watching(-1, actions, Vec::new());
        decision.taken = others.into_iter().map(|v| v.id).collect();
        decision
    }

    /// A viewer stops. The main slot left empty goes to the earliest viewer still there.
    pub fn release(&mut self, id: &str) -> ArbiterDecision {
        let Some(gone) = self.viewers.remove(id) else {
            return ArbiterDecision::watching(-1, Vec::new(), Vec::new());
        };
        let mut actions = Vec::new();
        let mut moves = Vec::new();
        let others = self.viewers();

        if others.is_empty() {
            if gone.slot > 0 {
                actions.push(TunerAction::clear(gone.slot - 1));
            }
            actions.push(TunerAction::stop());
            self.carrier = None;
            return ArbiterDecision::watching(-1, actions, moves);
        }

        if gone.slot > 0 {
            if others.iter().all(|v| v.slot != gone.slot) {
                actions.push(TunerAction::clear(gone.slot - 1));
            }
        } else if others.iter().all(|v| v.slot != 0) {
            // Hand-down: the earliest viewer's service moves to the main slot,
            // together with everyone watching the same service on its extra.
            let heir = &others[0];
            let old_slot = heir.slot;
            actions.push(TunerAction::with(TunerActionKind::SetMain, &heir.service));
            actions.push(TunerAction::clear(old_slot - 1));
            for moved in others.iter().filter(|v| v.slot == old_slot) {
                self.viewers.insert(moved.id.clone(), ArbiterViewer { slot: 0, ..moved.clone() });
                moves.push(SlotMove { viewer_id: moved.id.clone(), slot: 0 });
            }
        }

        ArbiterDecision::watching(-1, actions, moves)
    }

    /// Everyone gone at once (the receiver lost, sharing turned off).
    pub fn clear(&mut self) {
        self.viewers.clear();
        self.carrier = None;
    }

    fn free_slot(&self, asking: &str) -> Option<i32> {
        (0..EXTRA_SLOTS).find(|&engine| {
            !(self.slot_reserved)(engine) && !self.viewers.values().any(|v| v.id != asking && v.slot == engine + 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TunerActionKind::*;

    fn kinds(d: &ArbiterDecision) -> Vec<TunerActionKind> {
        d.actions.iter().map(|a| a.kind).collect()
    }

    #[test]
    fn rules_of_section_5() {
        let mut arbiter = TunerArbiter::new();
        let a = ArbiterService::new("sat:1:100", "11054H", true);
        let a_free = ArbiterService::new("sat:1:101", "11054H", false);
        let a_free2 = ArbiterService::new("sat:1:102", "11054H", false);
        let a_pay = ArbiterService::new("sat:1:103", "11054H", true);
        let b = ArbiterService::new("sat:1:200", "12000V", false);

        let first = arbiter.request("phone", "Phone", &a);
        assert!(first.outcome == WatchOutcome::Watching && first.slot == 0 && kinds(&first) == [TuneMain]);
        let busy = arbiter.request("tv", "TV", &b);
        assert!(busy.outcome == WatchOutcome::Busy && busy.by == "Phone" && busy.actions.is_empty());
        assert!(arbiter.viewer("phone").unwrap().service == a && arbiter.viewer("tv").is_none());

        let same = arbiter.request("tv", "TV", &a);
        assert!(same.outcome == WatchOutcome::Watching && same.slot == 0 && same.actions.is_empty());
        let pay = arbiter.request("laptop", "Laptop", &a_pay);
        assert_eq!(pay.outcome, WatchOutcome::ScrambledBusy);
        let extra = arbiter.request("laptop", "Laptop", &a_free);
        assert!(extra.slot == 1 && kinds(&extra) == [SetExtra] && extra.actions[0].engine_slot == 0);
        let share_extra = arbiter.request("tablet", "Tablet", &a_free);
        assert!(share_extra.slot == 1 && share_extra.actions.is_empty());
        let another = arbiter.request("tablet", "Tablet", &a_free2);
        assert!(another.slot == 2 && kinds(&another) == [SetExtra]);

        let tv_goes = arbiter.release("tv");
        assert!(tv_goes.actions.is_empty() && arbiter.owner().unwrap().id == "phone");
        let owner_goes = arbiter.release("phone");
        assert_eq!(kinds(&owner_goes), [SetMain, ClearExtra]);
        assert_eq!(owner_goes.moves, [SlotMove { viewer_id: "laptop".into(), slot: 0 }]);
        assert_eq!(arbiter.carrier(), Some("11054H"));

        let laptop_busy = arbiter.request("laptop", "Laptop", &b);
        assert!(laptop_busy.outcome == WatchOutcome::Busy && arbiter.viewer("laptop").unwrap().slot == 0);
        arbiter.release("tablet");
        let last = arbiter.release("laptop");
        assert!(last.actions.iter().any(|x| x.kind == Stop) && arbiter.carrier().is_none());
    }

    #[test]
    fn reserved_and_full_slots() {
        let mut arbiter = TunerArbiter::new();
        arbiter.request("owner", "Owner", &ArbiterService::new("k0", "c", true));
        arbiter.slot_reserved = Arc::new(|slot| slot < 8);
        let one = arbiter.request("v1", "V1", &ArbiterService::new("k1", "c", false));
        let none = arbiter.request("v2", "V2", &ArbiterService::new("k2", "c", false));
        assert!(one.slot == 9 && none.outcome == WatchOutcome::Busy && none.by == "Owner");
    }

    #[test]
    fn the_server_player_preempts() {
        let mut arbiter = TunerArbiter::new();
        let main = ArbiterService::new("k0", "c", false);
        let scrambled = ArbiterService::new("k9", "c", true);
        arbiter.request("phone", "Phone", &main);
        let pc = arbiter.preempt(LOCAL_VIEWER, "PC", &ArbiterService::new("k1", "c", false));
        assert!(pc.slot == 0 && pc.taken.is_empty());
        assert_eq!(pc.moves, [SlotMove { viewer_id: "phone".into(), slot: 1 }]);
        assert_eq!(kinds(&pc), [SetMain, SetExtra]);

        let mut arbiter = TunerArbiter::new();
        arbiter.request("phone", "Phone", &scrambled);
        arbiter.request("tv", "TV", &ArbiterService::new("k2", "c", false));
        let pc = arbiter.preempt(LOCAL_VIEWER, "PC", &main);
        assert!(pc.taken == ["phone"] && arbiter.viewer("tv").unwrap().slot == 1);

        let other = arbiter.preempt(LOCAL_VIEWER, "PC", &ArbiterService::new("x", "d", false));
        assert!(other.taken == ["tv"] && kinds(&other) == [ClearExtra, TuneMain]);
        let next = arbiter.request("tv", "TV", &main);
        assert!(next.outcome == WatchOutcome::Busy && next.by == "PC");

        arbiter.request("tv", "TV", &ArbiterService::new("y", "d", false));
        let all = arbiter.take_all();
        assert!(all.taken == ["tv"] && arbiter.viewer(LOCAL_VIEWER).is_some());
    }
}
