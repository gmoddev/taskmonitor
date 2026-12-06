use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProcessIdentity {
    pub Pid: u32,
    pub CreationTime: u64,
    /// Nonzero for an inaccessible identity; valid only in this observation.
    pub Observation: u64,
}

impl ProcessIdentity {
    pub fn IsStable(self) -> bool {
        self.CreationTime != 0 && self.Observation == 0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryCounters {
    pub PrivateBytes: u64,
    pub PrivateResidentBytes: Option<u64>,
    pub WorkingSetBytes: u64,
    pub Handles: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct ProcessRecord {
    pub Identity: ProcessIdentity,
    pub ParentPid: u32,
    pub Name: Arc<str>,
    pub Path: Option<Arc<str>>,
    pub Memory: Option<MemoryCounters>,
    pub SampledAtMs: u64,
    pub Threads: u32,
    pub HasWindow: bool,
    pub Parent: Option<ProcessIdentity>,
    pub Application: ProcessIdentity,
}

#[derive(Clone, Debug)]
pub struct ApplicationRecord {
    pub Identity: ProcessIdentity,
    pub Name: Arc<str>,
    pub Path: Option<Arc<str>>,
    pub AnchorObserved: bool,
    pub Members: Vec<ProcessIdentity>,
    pub PrivateBytes: Option<u64>,
    pub PrivateResidentBytes: Option<u64>,
    pub KnownMemoryCount: usize,
    pub KnownResidentCount: usize,
}

impl ApplicationRecord {
    pub fn IsComplete(&self) -> bool {
        self.KnownMemoryCount == self.Members.len()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SystemCounters {
    pub TotalPhysicalBytes: u64,
    pub CommitBytes: u64,
    pub CommitLimitBytes: u64,
    pub AvailableBytes: u64,
    pub NonpagedPoolBytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub Generation: u64,
    pub ObservedAtMs: u64,
    pub Processes: Vec<ProcessRecord>,
    pub Applications: Vec<ApplicationRecord>,
    pub System: SystemCounters,
    pub CollectionMs: u64,
    pub Complete: bool,
    pub Status: String,
    pub Changes: HashMap<ProcessIdentity, MemoryChange>,
}

#[derive(Clone, Debug, Default)]
pub struct MemoryChange {
    pub Total: Option<i128>,
    pub Continuing: Option<i128>,
    pub Added: Option<i128>,
    pub Removed: Option<i128>,
    pub AddedCount: usize,
    pub RemovedCount: usize,
}

pub fn AttributeChanges(
    Previous: &Snapshot,
    Current: &Snapshot,
) -> HashMap<ProcessIdentity, MemoryChange> {
    if !Previous.Complete || !Current.Complete {
        return HashMap::new();
    }
    let Old: HashMap<_, _> = Previous.Processes.iter().map(|P| (P.Identity, P)).collect();
    let New: HashMap<_, _> = Current.Processes.iter().map(|P| (P.Identity, P)).collect();
    let mut Changes = HashMap::new();
    for App in &Current.Applications {
        let Some(Before) = Previous
            .Applications
            .iter()
            .find(|A| A.Identity == App.Identity)
        else {
            continue;
        };
        let Sum = |Keys: Vec<&ProcessIdentity>,
                   Records: &HashMap<ProcessIdentity, &ProcessRecord>|
         -> Option<i128> {
            Keys.iter().try_fold(0i128, |Total, Key| {
                Some(Total + Records.get(Key)?.Memory?.PrivateBytes as i128)
            })
        };
        let Added: Vec<_> = App
            .Members
            .iter()
            .filter(|Key| !Before.Members.contains(Key))
            .collect();
        let Removed: Vec<_> = Before
            .Members
            .iter()
            .filter(|Key| !App.Members.contains(Key))
            .collect();
        let Continuing: Vec<_> = App
            .Members
            .iter()
            .filter(|Key| Before.Members.contains(Key))
            .collect();
        Changes.insert(
            App.Identity,
            MemoryChange {
                Total: if App.IsComplete() && Before.IsComplete() {
                    Some(
                        App.PrivateBytes.unwrap_or(0) as i128
                            - Before.PrivateBytes.unwrap_or(0) as i128,
                    )
                } else {
                    None
                },
                Continuing: Sum(Continuing.clone(), &New)
                    .zip(Sum(Continuing, &Old))
                    .map(|(A, B)| A - B),
                Added: Sum(Added.clone(), &New),
                Removed: Sum(Removed.clone(), &Old),
                AddedCount: Added.len(),
                RemovedCount: Removed.len(),
            },
        );
    }
    Changes
}

/// Snapshot reconstruction is deliberately conservative. A reported PID becomes a
/// relationship only after both identities and their creation ordering are known.
pub fn BuildRelationships(Processes: &mut [ProcessRecord]) -> Vec<ApplicationRecord> {
    RelationshipTracker::default().Build(Processes)
}

#[derive(Default)]
pub struct RelationshipTracker {
    Membership: HashMap<ProcessIdentity, ProcessIdentity>,
    Parents: HashMap<ProcessIdentity, ProcessIdentity>,
    Anchors: HashMap<ProcessIdentity, (Arc<str>, Option<Arc<str>>)>,
}

impl RelationshipTracker {
    pub fn Build(&mut self, Processes: &mut [ProcessRecord]) -> Vec<ApplicationRecord> {
        let ByPid: HashMap<u32, usize> = Processes
            .iter()
            .enumerate()
            .map(|(Index, Process)| (Process.Identity.Pid, Index))
            .collect();
        let Identities: Vec<_> = Processes.iter().map(|Process| Process.Identity).collect();
        for Process in Processes.iter_mut() {
            Process.Parent = ByPid.get(&Process.ParentPid).and_then(|Index| {
                let Parent = Identities[*Index];
                (Parent.IsStable()
                    && Process.Identity.IsStable()
                    && Parent.Pid != Process.Identity.Pid
                    && Parent.CreationTime < Process.Identity.CreationTime)
                    .then_some(Parent)
            });
            if let Some(Parent) = Process.Parent {
                self.Parents.insert(Process.Identity, Parent);
            } else if Process.Identity.IsStable() {
                Process.Parent = self.Parents.get(&Process.Identity).copied();
            }
        }
        let Parents: HashMap<_, _> = Processes
            .iter()
            .map(|Process| {
                (
                    Process.Identity,
                    (Process.Parent, Process.HasWindow, IsLaunchBoundary(Process)),
                )
            })
            .collect();
        // A visible-window owner anchors an application; a separate visible-window
        // owner is not swallowed into its launcher's group. Headless chains stop at
        // known launcher boundaries; retained membership takes priority on later passes.
        for Process in Processes.iter_mut() {
            let mut Current = Process.Identity;
            let mut Seen = HashSet::new();
            if let Some(Previous) = self.Membership.get(&Process.Identity) {
                Process.Application = *Previous;
                continue;
            }
            let mut Anchor = Current;
            while Seen.insert(Current) {
                if let Some(Known) = self.Membership.get(&Current) {
                    Anchor = *Known;
                    break;
                }
                let Some((Parent, HasWindow, _)) = Parents.get(&Current) else {
                    break;
                };
                if *HasWindow {
                    Anchor = Current;
                    break;
                }
                let Some(Parent) = Parent else { break };
                if Parents
                    .get(Parent)
                    .is_some_and(|(_, _, Boundary)| *Boundary)
                {
                    Anchor = Current;
                    break;
                }
                if !Parents.contains_key(Parent) {
                    break;
                }
                Current = *Parent;
                Anchor = Current;
            }
            Process.Application = Anchor;
            if Process.Identity.IsStable() {
                self.Membership.insert(Process.Identity, Anchor);
            }
        }
        for Process in Processes.iter() {
            if Process.Identity == Process.Application {
                self.Anchors.insert(
                    Process.Identity,
                    (Arc::clone(&Process.Name), Process.Path.clone()),
                );
            }
        }
        let mut Groups: HashMap<ProcessIdentity, ApplicationRecord> = HashMap::new();
        for Process in Processes.iter() {
            let Group = Groups
                .entry(Process.Application)
                .or_insert_with(|| ApplicationRecord {
                    Identity: Process.Application,
                    Name: self
                        .Anchors
                        .get(&Process.Application)
                        .map(|Info| Arc::clone(&Info.0))
                        .unwrap_or_else(|| Arc::clone(&Process.Name)),
                    Path: self
                        .Anchors
                        .get(&Process.Application)
                        .and_then(|Info| Info.1.clone()),
                    AnchorObserved: Processes.iter().any(|P| P.Identity == Process.Application),
                    Members: Vec::new(),
                    PrivateBytes: None,
                    PrivateResidentBytes: None,
                    KnownMemoryCount: 0,
                    KnownResidentCount: 0,
                });
            Group.Members.push(Process.Identity);
            if let Some(Memory) = Process.Memory {
                Group.PrivateBytes = Some(
                    Group
                        .PrivateBytes
                        .unwrap_or(0)
                        .saturating_add(Memory.PrivateBytes),
                );
                Group.KnownMemoryCount += 1;
                if let Some(Resident) = Memory.PrivateResidentBytes {
                    Group.PrivateResidentBytes = Some(
                        Group
                            .PrivateResidentBytes
                            .unwrap_or(0)
                            .saturating_add(Resident),
                    );
                    Group.KnownResidentCount += 1;
                }
            }
        }
        let mut Result: Vec<_> = Groups.into_values().collect();
        Result.sort_by(|A, B| {
            B.PrivateBytes
                .cmp(&A.PrivateBytes)
                .then_with(|| A.Identity.cmp(&B.Identity))
        });
        let Live: HashSet<_> = Processes.iter().map(|P| P.Identity).collect();
        let ActiveAnchors: HashSet<_> = Processes.iter().map(|P| P.Application).collect();
        self.Membership.retain(|Key, _| Live.contains(Key));
        self.Parents.retain(|Key, _| Live.contains(Key));
        self.Anchors.retain(|Key, _| ActiveAnchors.contains(Key));
        Result
    }
}

fn IsLaunchBoundary(Process: &ProcessRecord) -> bool {
    let Some(Path) = &Process.Path else {
        return false;
    };
    let Path = Path.to_ascii_lowercase();
    Path.ends_with("\\windows\\explorer.exe")
        || Path.ends_with("\\windows\\system32\\cmd.exe")
        || Path.ends_with("\\windows\\system32\\services.exe")
        || Path.ends_with("\\windows\\system32\\windowspowershell\\v1.0\\powershell.exe")
}

pub fn FormatBytes(Bytes: u64) -> String {
    if Bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", Bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{:.1} MiB", Bytes as f64 / (1024.0 * 1024.0))
    }
}

/// User-provided text is quoted and spreadsheet formulas are neutralized.
pub fn CsvText(Text: &str) -> String {
    let Dangerous = Text
        .trim_start()
        .starts_with(['=', '+', '-', '@', '\t', '\r']);
    format!(
        "\"{}{}\"",
        if Dangerous { "'" } else { "" },
        Text.replace('"', "\"\"")
    )
}

#[cfg(test)]
mod Tests {
    use super::*;
    fn Process(Pid: u32, Time: u64, ParentPid: u32, Window: bool) -> ProcessRecord {
        let Identity = ProcessIdentity {
            Pid,
            CreationTime: Time,
            Observation: 0,
        };
        ProcessRecord {
            Identity,
            ParentPid,
            Name: format!("App{Pid}").into(),
            Path: None,
            Memory: Some(MemoryCounters {
                PrivateBytes: 100,
                PrivateResidentBytes: Some(50),
                ..Default::default()
            }),
            SampledAtMs: 0,
            Threads: 1,
            HasWindow: Window,
            Parent: None,
            Application: Identity,
        }
    }
    #[test]
    fn PidReuseCannotCreateFalseParent() {
        let mut Rows = vec![Process(10, 300, 0, true), Process(20, 200, 10, false)];
        BuildRelationships(&mut Rows);
        assert_eq!(Rows[1].Parent, None);
        assert_eq!(Rows[1].Application, Rows[1].Identity);
    }
    #[test]
    fn SeparateWindowAndMissingCountersPreserveTruth() {
        let mut Rows = vec![
            Process(10, 100, 0, true),
            Process(20, 200, 10, false),
            Process(30, 300, 10, true),
        ];
        Rows[1].Memory = None;
        let Groups = BuildRelationships(&mut Rows);
        let Root = Groups
            .iter()
            .find(|Group| Group.Identity.Pid == 10)
            .unwrap();
        assert_eq!(Root.Members.len(), 2);
        assert_eq!(Root.PrivateBytes, Some(100));
        assert!(!Root.IsComplete());
        assert_eq!(Rows[2].Application, Rows[2].Identity);
    }
    #[test]
    fn InaccessibleIdentitiesNeverFormRelationships() {
        let mut Rows = vec![Process(10, 0, 0, true), Process(20, 200, 10, false)];
        Rows[0].Identity.Observation = 1;
        BuildRelationships(&mut Rows);
        assert!(Rows[1].Parent.is_none());
    }
    #[test]
    fn CsvEscapesTextAndFormulas() {
        assert_eq!(CsvText("=SUM(1,2)"), "\"'=SUM(1,2)\"");
        assert_eq!(CsvText("a\"b,c"), "\"a\"\"b,c\"");
    }
    #[test]
    fn HidingWindowAndExitingAnchorPreserveObservedMembership() {
        let mut Tracker = RelationshipTracker::default();
        let mut Rows = vec![Process(10, 100, 0, true), Process(20, 200, 10, false)];
        Tracker.Build(&mut Rows);
        let Anchor = Rows[0].Identity;
        Rows[0].HasWindow = false;
        assert_eq!(Tracker.Build(&mut Rows).len(), 1);
        Rows.remove(0);
        let Groups = Tracker.Build(&mut Rows);
        assert_eq!(Rows[0].Application, Anchor);
        assert!(!Groups[0].AnchorObserved);
        assert_eq!(Groups[0].Members.len(), 1);
    }
    #[test]
    fn ExplorerDoesNotOwnIndependentHeadlessLaunches() {
        let mut Tracker = RelationshipTracker::default();
        let mut Rows = vec![
            Process(10, 100, 0, true),
            Process(20, 200, 10, false),
            Process(30, 300, 20, false),
        ];
        Rows[0].Path = Some("C:\\Windows\\explorer.exe".into());
        let Groups = Tracker.Build(&mut Rows);
        assert_eq!(Groups.len(), 2);
        assert_eq!(Rows[1].Application, Rows[1].Identity);
        assert_eq!(Rows[2].Application, Rows[1].Identity);
    }
    #[test]
    fn MemoryAttributionSeparatesContinuingGrowthAndAddedMembers() {
        let mut Tracker = RelationshipTracker::default();
        let mut Old = Snapshot {
            Processes: vec![Process(10, 100, 0, true)],
            Complete: true,
            ..Default::default()
        };
        Old.Applications = Tracker.Build(&mut Old.Processes);
        let mut New = Snapshot {
            Processes: vec![Process(10, 100, 0, true), Process(20, 200, 10, false)],
            Complete: true,
            ..Default::default()
        };
        New.Processes[0].Memory.as_mut().unwrap().PrivateBytes = 140;
        New.Applications = Tracker.Build(&mut New.Processes);
        let Changes = AttributeChanges(&Old, &New);
        let Delta = &Changes[&Old.Processes[0].Identity];
        assert_eq!(
            (Delta.Total, Delta.Continuing, Delta.Added, Delta.Removed),
            (Some(140), Some(40), Some(100), Some(0))
        );
    }
}
