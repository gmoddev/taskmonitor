use crate::history::SeriesKey;
use crate::model::{FormatBytes, ProcessIdentity, Snapshot};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Debug)]
pub struct ObservationEvent {
    pub UnixMs: u64,
    pub Kind: String,
    pub Title: String,
    pub Detail: String,
    pub Target: Option<SeriesKey>,
    pub Application: Option<ProcessIdentity>,
    pub Finding: bool,
}

impl ObservationEvent {
    pub fn Matches(&self, Key: SeriesKey) -> bool {
        self.Target == Some(Key) || Key.IsApplication && self.Application == Some(Key.Identity)
    }
}

#[derive(Default)]
pub struct EventStore {
    pub Items: VecDeque<ObservationEvent>,
    Previous: Option<Snapshot>,
    Survivors: HashSet<ProcessIdentity>,
}

impl EventStore {
    pub fn Add(&mut self, Event: ObservationEvent) {
        self.Items.push_front(Event);
        self.Items.truncate(512);
    }

    pub fn Observe(&mut self, Current: &Snapshot, UnixMs: u64) -> Vec<ObservationEvent> {
        if !Current.Complete {
            return Vec::new();
        }
        let Some(Previous) = self.Previous.replace(Current.clone()) else {
            return Vec::new();
        };
        let Old: HashMap<_, _> = Previous
            .Processes
            .iter()
            .filter(|P| P.Identity.IsStable())
            .map(|P| (P.Identity, P))
            .collect();
        let New: HashMap<_, _> = Current
            .Processes
            .iter()
            .filter(|P| P.Identity.IsStable())
            .map(|P| (P.Identity, P))
            .collect();
        let mut Events = Vec::new();
        for Process in Current.Processes.iter().filter(|P| P.Identity.IsStable()) {
            if !Old.contains_key(&Process.Identity) {
                Events.push(ObservationEvent { UnixMs, Kind: "Process observed".into(), Title: Process.Name.to_string(),
                    Detail: format!("PID {} first appeared between discovery passes. Creation time is verified; detection has approximately 5-second resolution.", Process.Identity.Pid),
                    Target: Some(SeriesKey { Identity: Process.Identity, IsApplication: false }), Application: Some(Process.Application), Finding: false });
            }
            if let Some(Former) = Old.get(&Process.Identity)
                && Former.Application != Process.Identity
                && !New.contains_key(&Former.Application)
                && self.Survivors.insert(Process.Identity)
            {
                Events.push(ObservationEvent { UnixMs, Kind: "Surviving process".into(), Title: Process.Name.to_string(),
                    Detail: format!("PID {} remains observed after its former application anchor (PID {}) is no longer observed. It may be intended background work; abandonment is not established.", Process.Identity.Pid, Former.Application.Pid),
                    Target: Some(SeriesKey { Identity: Process.Identity, IsApplication: false }), Application: Some(Former.Application), Finding: true });
            }
        }
        self.Survivors.retain(|Key| New.contains_key(Key));
        for Process in Previous.Processes.iter().filter(|P| P.Identity.IsStable()) {
            if !New.contains_key(&Process.Identity) {
                Events.push(ObservationEvent { UnixMs, Kind: "Process no longer observed".into(), Title: Process.Name.to_string(),
                    Detail: format!("PID {} disappeared between complete discovery passes. Its history remains separate from any later process reusing the PID.", Process.Identity.Pid),
                    Target: Some(SeriesKey { Identity: Process.Identity, IsApplication: false }), Application: Some(Process.Application), Finding: false });
            }
        }
        for App in &Current.Applications {
            if let Some(Before) = Previous
                .Applications
                .iter()
                .find(|Old| Old.Identity == App.Identity)
            {
                let Added = App
                    .Members
                    .iter()
                    .filter(|Key| !Before.Members.contains(Key))
                    .count();
                let Removed = Before
                    .Members
                    .iter()
                    .filter(|Key| !App.Members.contains(Key))
                    .count();
                if Added + Removed == 0 {
                    continue;
                }
                let Delta = if App.IsComplete() && Before.IsComplete() {
                    let Amount = App.PrivateBytes.unwrap_or(0) as i128
                        - Before.PrivateBytes.unwrap_or(0) as i128;
                    format!(
                        "{}{}",
                        if Amount >= 0 { "+" } else { "−" },
                        FormatBytes(Amount.unsigned_abs().min(u64::MAX as u128) as u64)
                    )
                } else {
                    "unavailable because some members are unreadable".into()
                };
                Events.push(ObservationEvent { UnixMs, Kind: "Process membership changed".into(), Title: App.Name.to_string(),
                    Detail: format!("{Added} additional processes observed; {Removed} no longer observed. Group private commit changed {Delta}. Membership and memory changed independently; cause is not established."),
                    Target: Some(SeriesKey { Identity: App.Identity, IsApplication: true }), Application: Some(App.Identity), Finding: Added > 0 });
            }
        }
        for Event in &Events {
            self.Add(Event.clone());
        }
        Events
    }
}

#[cfg(test)]
mod Tests {
    use super::*;
    use crate::model::*;
    fn SnapshotWith(Child: bool) -> Snapshot {
        let Key = ProcessIdentity {
            Pid: 1,
            CreationTime: 1,
            Observation: 0,
        };
        let ChildKey = ProcessIdentity {
            Pid: 2,
            CreationTime: 2,
            Observation: 0,
        };
        let mut Processes = vec![ProcessRecord {
            Identity: Key,
            ParentPid: 0,
            Name: "App".into(),
            Path: None,
            Memory: Some(MemoryCounters {
                PrivateBytes: 100,
                ..Default::default()
            }),
            SampledAtMs: 0,
            Threads: 1,
            HasWindow: true,
            Parent: None,
            Application: Key,
        }];
        if Child {
            Processes.push(ProcessRecord {
                Identity: ChildKey,
                ParentPid: 1,
                Name: "Helper".into(),
                Path: None,
                Memory: Some(MemoryCounters {
                    PrivateBytes: 50,
                    ..Default::default()
                }),
                SampledAtMs: 0,
                Threads: 1,
                HasWindow: false,
                Parent: None,
                Application: Key,
            });
        }
        let Applications = BuildRelationships(&mut Processes);
        Snapshot {
            Processes,
            Applications,
            Complete: true,
            ..Default::default()
        }
    }
    #[test]
    fn BaselineAndIncompletePassDoNotInventLaunches() {
        let mut Store = EventStore::default();
        assert!(Store.Observe(&SnapshotWith(false), 0).is_empty());
        let mut Partial = SnapshotWith(true);
        Partial.Complete = false;
        assert!(Store.Observe(&Partial, 1).is_empty());
        let Events = Store.Observe(&SnapshotWith(true), 2);
        assert_eq!(Events.iter().filter(|E| E.Finding).count(), 1);
        assert!(
            Events.iter().any(
                |E| E.Kind == "Process membership changed" && E.Detail.contains("1 additional")
            )
        );
    }
}
