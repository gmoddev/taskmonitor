use crate::events::{EventStore, ObservationEvent};
use crate::history::{HistoryStore, Sample, SeriesKey};
use crate::metadata::{ImageDetails, ProcessDetails};
use crate::model::*;
use crate::startup::{StartupChange, StartupEntry, StartupMonitor};
use crate::storage::{HistoryRequest, HistoryResult, Storage};
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_APP,
};

pub const DATA_READY: u32 = WM_APP + 10;

pub struct SharedState {
    pub Snapshot: Arc<Snapshot>,
    pub History: HistoryStore,
    pub Watched: HashSet<SeriesKey>,
    pub StartupEntries: Vec<StartupEntry>,
    pub StartupChanges: VecDeque<StartupChange>,
    pub StartupStatus: String,
    pub WorkerStatus: String,
    pub Events: EventStore,
    pub Images: HashMap<String, ImageDetails>,
    pub ImageQueue: VecDeque<String>,
    pub InspectRequest: Option<(ProcessIdentity, String)>,
    pub Details: Option<ProcessDetails>,
    pub HistoryRequest: Option<HistoryRequest>,
    pub HistoryResult: HistoryResult,
    pub HistoryStatus: String,
    pub StoredSeries: Vec<crate::storage::HistoricalSeries>,
    pub PinnedPaths: HashSet<String>,
    pub PinsDirty: bool,
    pub Revision: u64,
    pub Diagnostics: crate::diagnostics::Diagnostics,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            Snapshot: Arc::new(Snapshot::default()),
            History: HistoryStore::default(),
            Watched: HashSet::new(),
            StartupEntries: Vec::new(),
            StartupChanges: VecDeque::new(),
            StartupStatus: "Startup inventory pending…".to_string(),
            WorkerStatus: String::new(),
            Events: EventStore::default(),
            Images: HashMap::new(),
            ImageQueue: VecDeque::new(),
            InspectRequest: None,
            Details: None,
            HistoryRequest: None,
            HistoryResult: HistoryResult::default(),
            HistoryStatus: "Local history pending".into(),
            StoredSeries: Vec::new(),
            PinnedPaths: HashSet::new(),
            PinsDirty: false,
            Revision: 0,
            Diagnostics: Default::default(),
        }
    }
}

pub struct Collector {
    pub State: Arc<Mutex<SharedState>>,
    Stop: Arc<AtomicBool>,
    WakeEvent: usize,
    NotificationWindow: Arc<AtomicUsize>,
    Worker: Option<JoinHandle<()>>,
}

impl Collector {
    pub fn Start() -> std::io::Result<Self> {
        let State = Arc::new(Mutex::new(SharedState::default()));
        let Stop = Arc::new(AtomicBool::new(false));
        let WakeEvent = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if WakeEvent.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let WakeValue = WakeEvent as usize;
        let NotificationWindow = Arc::new(AtomicUsize::new(0));
        let WorkerWindow = Arc::clone(&NotificationWindow);
        let WorkerState = Arc::clone(&State);
        let WorkerStop = Arc::clone(&Stop);
        let Worker = std::thread::Builder::new().name("TaskLensCollector".to_string()).spawn(move || {
            let Result = std::panic::catch_unwind(|| CollectLoop(&WorkerState, &WorkerStop, WakeValue, &WorkerWindow));
            if Result.is_err() {
                let mut Shared=WorkerState.lock().unwrap_or_else(|Error| Error.into_inner());
                Shared.WorkerStatus="Collection stopped after an internal error. Existing observations remain available.".to_string();
                Shared.Revision+=1;drop(Shared);
                let Window=WorkerWindow.load(Ordering::Acquire);if Window!=0{unsafe{PostMessageW(Window as HWND,DATA_READY,0,0);}}
            }
        });
        let Worker = match Worker {
            Ok(Worker) => Worker,
            Err(Error) => {
                unsafe {
                    CloseHandle(WakeEvent);
                }
                return Err(Error);
            }
        };
        Ok(Self {
            State,
            Stop,
            WakeEvent: WakeValue,
            NotificationWindow,
            Worker: Some(Worker),
        })
    }
    pub fn NotifyWindow(&self, Window: HWND) {
        self.NotificationWindow
            .store(Window as usize, Ordering::Release);
    }
    pub fn Wake(&self) {
        unsafe {
            SetEvent(self.WakeEvent as HANDLE);
        }
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        self.NotificationWindow.store(0, Ordering::Release);
        self.Stop.store(true, Ordering::Release);
        self.Wake();
        if let Some(Worker) = self.Worker.take() {
            let _ = Worker.join();
        }
        unsafe {
            CloseHandle(self.WakeEvent as HANDLE);
        }
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn FileTime(Time: FILETIME) -> u64 {
    (Time.dwHighDateTime as u64) << 32 | Time.dwLowDateTime as u64
}

pub fn UnixMs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn QueryProcess(Pid: u32) -> Option<OwnedHandle> {
    let Handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, Pid) };
    (!Handle.is_null()).then_some(OwnedHandle(Handle))
}

fn CreationTime(Handle: HANDLE) -> Option<u64> {
    unsafe {
        let (mut Creation, mut Exit, mut Kernel, mut User) =
            (zeroed(), zeroed(), zeroed(), zeroed());
        (GetProcessTimes(Handle, &mut Creation, &mut Exit, &mut Kernel, &mut User) != 0)
            .then(|| FileTime(Creation))
    }
}

fn Memory(Handle: HANDLE) -> Option<MemoryCounters> {
    unsafe {
        let mut Counters: PROCESS_MEMORY_COUNTERS_EX2 = zeroed();
        Counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let Extended = GetProcessMemoryInfo(
            Handle,
            (&mut Counters as *mut PROCESS_MEMORY_COUNTERS_EX2).cast(),
            Counters.cb,
        ) != 0;
        if !Extended {
            Counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            if GetProcessMemoryInfo(
                Handle,
                (&mut Counters as *mut PROCESS_MEMORY_COUNTERS_EX2).cast(),
                Counters.cb,
            ) == 0
            {
                return None;
            }
        }
        let mut Handles = 0;
        let HasHandles = GetProcessHandleCount(Handle, &mut Handles) != 0;
        Some(MemoryCounters {
            PrivateBytes: Counters.PrivateUsage as u64,
            PrivateResidentBytes: Extended.then_some(Counters.PrivateWorkingSetSize as u64),
            WorkingSetBytes: Counters.WorkingSetSize as u64,
            Handles: HasHandles.then_some(Handles),
        })
    }
}

unsafe extern "system" fn WindowOwner(Window: HWND, Context: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(Window) != 0 {
            let mut Pid = 0;
            GetWindowThreadProcessId(Window, &mut Pid);
            let Windows = &mut *(Context as *mut HashMap<u32, u64>);
            if let std::collections::hash_map::Entry::Vacant(Entry) = Windows.entry(Pid)
                && let Some(Handle) = QueryProcess(Pid)
                && let Some(Time) = CreationTime(Handle.0)
            {
                Entry.insert(Time);
            }
        }
    }
    1
}

#[cfg(test)]
fn FullSnapshot(Generation: u64, NowMs: u64) -> Snapshot {
    let mut Snapshot = FullSnapshotCached(Generation, NowMs, &mut HashMap::new());
    Snapshot.Applications = BuildRelationships(&mut Snapshot.Processes);
    Snapshot
}

type MetadataCache = HashMap<ProcessIdentity, (Arc<str>, Option<Arc<str>>)>;
fn FullSnapshotCached(Generation: u64, NowMs: u64, Cache: &mut MetadataCache) -> Snapshot {
    let Started = Instant::now();
    let Boundary = 116_444_736_000_000_000u64
        + SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
            / 100;
    let mut Snapshot = Snapshot {
        Generation,
        ObservedAtMs: NowMs,
        Complete: true,
        ..Default::default()
    };
    unsafe {
        let Raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if Raw == INVALID_HANDLE_VALUE {
            Snapshot.Complete = false;
            Snapshot.Status =
                "Process enumeration unavailable; previous observation retained.".to_string();
            return Snapshot;
        }
        let ToolHelp = OwnedHandle(Raw);
        let mut Windows = HashMap::new();
        EnumWindows(
            Some(WindowOwner),
            (&mut Windows as *mut HashMap<u32, u64>) as LPARAM,
        );
        let mut Entry: PROCESSENTRY32W = zeroed();
        Entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut PathBuffer = vec![0u16; 32768];
        let mut HasEntry = Process32FirstW(ToolHelp.0, &mut Entry) != 0;
        while HasEntry {
            if Snapshot.Processes.len() >= 16384 {
                Snapshot.Complete = false;
                Snapshot.Status =
                    "Process inventory limit reached; totals are partial.".to_string();
                break;
            }
            let NameLength = Entry
                .szExeFile
                .iter()
                .position(|Char| *Char == 0)
                .unwrap_or(Entry.szExeFile.len());
            let mut Record = ProcessRecord {
                Identity: ProcessIdentity {
                    Pid: Entry.th32ProcessID,
                    CreationTime: 0,
                    Observation: Generation,
                },
                ParentPid: Entry.th32ParentProcessID,
                Name: String::from_utf16_lossy(&Entry.szExeFile[..NameLength]).into(),
                Path: None,
                Memory: None,
                SampledAtMs: NowMs,
                Threads: Entry.cntThreads,
                HasWindow: false,
                Parent: None,
                Application: ProcessIdentity::default(),
            };
            if let Some(Handle) = QueryProcess(Entry.th32ProcessID)
                && let Some(Created) = CreationTime(Handle.0)
                && Created <= Boundary
            {
                Record.Identity.CreationTime = Created;
                Record.Identity.Observation = 0;
                Record.HasWindow = Windows.get(&Record.Identity.Pid) == Some(&Created);
                Record.Memory = Memory(Handle.0);
                if let Some((Name, Path)) = Cache.get(&Record.Identity) {
                    Record.Name = Arc::clone(Name);
                    Record.Path = Path.clone();
                } else {
                    let mut Length = PathBuffer.len() as u32;
                    if QueryFullProcessImageNameW(Handle.0, 0, PathBuffer.as_mut_ptr(), &mut Length)
                        != 0
                    {
                        Record.Path =
                            Some(String::from_utf16_lossy(&PathBuffer[..Length as usize]).into());
                    }
                    Cache.insert(
                        Record.Identity,
                        (Arc::clone(&Record.Name), Record.Path.clone()),
                    );
                }
            }
            Snapshot.Processes.push(Record);
            HasEntry = Process32NextW(ToolHelp.0, &mut Entry) != 0;
        }
        if windows_sys::Win32::Foundation::GetLastError()
            != windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES
            && Snapshot.Complete
        {
            Snapshot.Complete = false;
            Snapshot.Status = "Process enumeration ended early; totals are partial.".to_string();
        }
    }
    let Live: HashSet<_> = Snapshot.Processes.iter().map(|P| P.Identity).collect();
    Cache.retain(|Key, _| Live.contains(Key));
    Snapshot.System = SystemMemory();
    Snapshot.CollectionMs = Started.elapsed().as_millis() as u64;
    Snapshot
}

fn SystemMemory() -> SystemCounters {
    unsafe {
        let mut Counters: PERFORMANCE_INFORMATION = zeroed();
        Counters.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
        if GetPerformanceInfo(&mut Counters, size_of::<PERFORMANCE_INFORMATION>() as u32) == 0 {
            return SystemCounters::default();
        }
        let Page = Counters.PageSize as u64;
        SystemCounters {
            TotalPhysicalBytes: Counters.PhysicalTotal as u64 * Page,
            CommitBytes: Counters.CommitTotal as u64 * Page,
            CommitLimitBytes: Counters.CommitLimit as u64 * Page,
            AvailableBytes: Counters.PhysicalAvailable as u64 * Page,
            NonpagedPoolBytes: Counters.KernelNonpaged as u64 * Page,
        }
    }
}

fn Composition(Members: &[ProcessIdentity]) -> u64 {
    // Order-independent fingerprint; identity includes creation time. Changes
    // invalidate a group slope rather than blaming new members on a leak.
    Members.iter().fold(0u64, |Hash, Member| {
        Hash ^ Member.CreationTime.rotate_left(Member.Pid % 63)
            ^ (Member.Pid as u64).wrapping_mul(0x9e3779b97f4a7c15)
    })
}

fn Publish(
    State: &Arc<Mutex<SharedState>>,
    Snapshot: Arc<Snapshot>,
    Watched: &HashSet<SeriesKey>,
    WatchedOnly: bool,
) {
    let Unix = UnixMs();
    let mut Shared = State.lock().unwrap_or_else(|Error| Error.into_inner());
    for Process in &Snapshot.Processes {
        let ProcessKey = SeriesKey {
            Identity: Process.Identity,
            IsApplication: false,
        };
        let AppKey = SeriesKey {
            Identity: Process.Application,
            IsApplication: true,
        };
        let IsWatched = Watched.contains(&ProcessKey) || Watched.contains(&AppKey);
        // A group watch changes sampling cadence for every member, but only an
        // explicitly selected process needs its own hour-long raw buffer.
        let RetainWatched = Watched.contains(&ProcessKey);
        if WatchedOnly && !IsWatched {
            continue;
        }
        if let Some(Memory) = Process.Memory {
            Shared.History.Push(
                ProcessKey,
                Sample {
                    AtMs: Process.SampledAtMs,
                    UnixMs: Unix,
                    PrivateBytes: Memory.PrivateBytes,
                    ResidentBytes: Memory.PrivateResidentBytes,
                    ProcessCount: 1,
                    Composition: Process.Identity.CreationTime,
                    Complete: Snapshot.Complete,
                },
                RetainWatched,
            );
        } else {
            Shared
                .History
                .Missing(ProcessKey, Process.SampledAtMs, Unix, RetainWatched);
        }
    }
    for App in &Snapshot.Applications {
        let Key = SeriesKey {
            Identity: App.Identity,
            IsApplication: true,
        };
        let IsWatched = Watched.contains(&Key);
        if WatchedOnly && !IsWatched {
            continue;
        }
        if let Some(Private) = App.PrivateBytes {
            Shared.History.Push(
                Key,
                Sample {
                    AtMs: Snapshot.ObservedAtMs,
                    UnixMs: Unix,
                    PrivateBytes: Private,
                    ResidentBytes: if App.KnownResidentCount == App.Members.len() {
                        App.PrivateResidentBytes
                    } else {
                        None
                    },
                    ProcessCount: App.Members.len() as u32,
                    Composition: Composition(&App.Members),
                    Complete: Snapshot.Complete && App.IsComplete(),
                },
                IsWatched,
            );
        } else {
            Shared
                .History
                .Missing(Key, Snapshot.ObservedAtMs, Unix, IsWatched);
        }
    }
    Shared.History.Prune(Snapshot.ObservedAtMs);
    Shared.Snapshot = Snapshot;
    Shared.Revision += 1;
}

fn CollectLoop(
    State: &Arc<Mutex<SharedState>>,
    Stop: &Arc<AtomicBool>,
    WakeEvent: usize,
    NotificationWindow: &Arc<AtomicUsize>,
) {
    let Clock = Instant::now();
    let mut Generation = 0;
    let mut LastFull = Instant::now() - Duration::from_secs(10);
    let mut LastWatch = Instant::now() - Duration::from_secs(2);
    let mut LastStartup = Instant::now() - Duration::from_secs(60);
    let mut LastSave = Instant::now() - Duration::from_secs(60);
    let mut LastSavedUnix = 0;
    let mut LastStartupChange = 0;
    let mut Snapshot = Arc::new(Snapshot::default());
    let mut Cache = MetadataCache::new();
    let mut Relationships = RelationshipTracker::default();
    let mut Startup = None;
    let Smoke = std::env::args().any(|Arg| Arg == "--smoke-test");
    let Directory = if Smoke {
        std::env::current_dir()
            .unwrap_or_default()
            .join("artifacts")
            .join(format!("SmokeState-{}", std::process::id()))
    } else {
        crate::ui::DataDirectory()
    };
    let PinFile = Directory.join("Pins.txt");
    let mut Store: Option<Storage> = None;
    let mut StorageAttempted = false;
    let mut RegisteredGeneration = 0;
    let mut PendingEvents = Vec::new();
    let mut GrowthReported = HashSet::new();
    let mut Meter = crate::diagnostics::Meter::default();
    loop {
        if Stop.load(Ordering::Acquire) {
            break;
        }
        let NowMs = Clock.elapsed().as_millis() as u64;
        let mut Changed = false;
        let mut Watched = State
            .lock()
            .unwrap_or_else(|E| E.into_inner())
            .Watched
            .clone();
        if LastFull.elapsed() >= Duration::from_secs(5) {
            let Delay = LastFull.elapsed().as_millis().saturating_sub(5000) as u64;
            Generation += 1;
            let mut New = FullSnapshotCached(Generation, NowMs, &mut Cache);
            New.Applications = if New.Complete {
                Relationships.Build(&mut New.Processes)
            } else {
                BuildRelationships(&mut New.Processes)
            };
            New.Changes = AttributeChanges(&Snapshot, &New);
            if New.Processes.is_empty() && !New.Complete {
                State.lock().unwrap_or_else(|E| E.into_inner()).WorkerStatus = New.Status;
            } else {
                Snapshot = Arc::new(New);
                {
                    let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
                    let Live: HashSet<_> = Snapshot.Processes.iter().map(|P| P.Identity).collect();
                    if Snapshot.Complete {
                        Shared.Watched.retain(|Key| {
                            if Key.IsApplication {
                                Snapshot
                                    .Applications
                                    .iter()
                                    .any(|App| App.Identity == Key.Identity)
                            } else {
                                Live.contains(&Key.Identity)
                            }
                        });
                    }
                    for App in &Snapshot.Applications {
                        if Shared
                            .PinnedPaths
                            .contains(&App.Path.as_deref().unwrap_or("").to_lowercase())
                            && Shared.Watched.len() < 16
                        {
                            Shared.Watched.insert(SeriesKey {
                                Identity: App.Identity,
                                IsApplication: true,
                            });
                        }
                    }
                    Watched = Shared.Watched.clone();
                    PendingEvents.extend(Shared.Events.Observe(&Snapshot, UnixMs()));
                    PendingEvents.truncate(512);
                    Shared.WorkerStatus.clear();
                }
                Publish(State, Arc::clone(&Snapshot), &Watched, false);
            }
            LastFull = Instant::now();
            LastWatch = Instant::now();
            let Own = Snapshot
                .Processes
                .iter()
                .find(|P| P.Identity.Pid == std::process::id())
                .and_then(|P| P.Memory);
            let Dropped = State
                .lock()
                .unwrap_or_else(|E| E.into_inner())
                .History
                .DroppedPoints;
            Meter.Sample(
                Own.map(|M| M.PrivateBytes),
                Own.and_then(|M| M.PrivateResidentBytes),
                if Generation > 1 { Delay } else { 0 },
                Dropped,
            );
            State.lock().unwrap_or_else(|E| E.into_inner()).Diagnostics = Meter.Values.clone();
            Changed = true;
        } else if !Watched.is_empty() && LastWatch.elapsed() >= Duration::from_secs(1) {
            let Started = Instant::now();
            let Current = Arc::make_mut(&mut Snapshot);
            Current.ObservedAtMs = NowMs;
            for Process in &mut Current.Processes {
                if !Process.Identity.IsStable()
                    || (!Watched.contains(&SeriesKey {
                        Identity: Process.Identity,
                        IsApplication: false,
                    }) && !Watched.contains(&SeriesKey {
                        Identity: Process.Application,
                        IsApplication: true,
                    }))
                {
                    continue;
                }
                Process.Memory = None;
                Process.SampledAtMs = NowMs;
                if let Some(Handle) = QueryProcess(Process.Identity.Pid)
                    && CreationTime(Handle.0) == Some(Process.Identity.CreationTime)
                {
                    Process.Memory = Memory(Handle.0);
                }
            }
            Current.Applications = Relationships.Build(&mut Current.Processes);
            Current.System = SystemMemory();
            Current.CollectionMs = Started.elapsed().as_millis() as u64;
            Publish(State, Arc::clone(&Snapshot), &Watched, true);
            LastWatch = Instant::now();
            Changed = true;
        }
        if !StorageAttempted {
            StorageAttempted = true;
            match Storage::Open(
                &Directory.join("History.sqlite"),
                format!("{}-{}", UnixMs(), std::process::id()),
            ) {
                Ok(Database) => {
                    let Archived = Database.HistoricalEvents().unwrap_or_default();
                    let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
                    for Event in Archived.into_iter().rev() {
                        Shared.Events.Add(Event);
                    }
                    Shared.PinnedPaths = crate::storage::LoadPins(&PinFile);
                    Shared.HistoryStatus.clone_from(&Database.Status);
                    Store = Some(Database);
                }
                Err(Error) => {
                    State
                        .lock()
                        .unwrap_or_else(|E| E.into_inner())
                        .HistoryStatus = Error
                }
            }
            Changed = true;
        }
        if RegisteredGeneration != Snapshot.Generation {
            if let Some(Database) = Store.as_mut() {
                let Result = Database.Register(&Snapshot, UnixMs());
                let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
                if let Err(Error) = Result {
                    Shared.HistoryStatus = format!("History registration deferred: {Error}");
                }
                Shared.StoredSeries.clone_from(&Database.AllSeries);
                Shared.Revision += 1;
            }
            RegisteredGeneration = Snapshot.Generation;
        }
        let Startup = Startup.get_or_insert_with(StartupMonitor::New);
        if LastStartup.elapsed() >= Duration::from_secs(30) || Startup.HasNotification() {
            Startup.Refresh(UnixMs());
            let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            for Change in Startup
                .Changes
                .iter()
                .rev()
                .filter(|C| C.AtUnixMs > LastStartupChange)
            {
                let Event = ObservationEvent {
                    UnixMs: Change.AtUnixMs,
                    Kind: format!("Startup {}", Change.Kind.to_lowercase()),
                    Title: Change.Entry.Name.clone(),
                    Detail: format!(
                        "{} · {}. Writer attribution is unavailable.",
                        Change.Entry.Source, Change.Entry.Target
                    ),
                    Target: None,
                    Application: None,
                    Finding: Change.Kind == "Added",
                };
                Shared.Events.Add(Event.clone());
                PendingEvents.push(Event);
            }
            LastStartupChange = Startup
                .Changes
                .front()
                .map_or(LastStartupChange, |C| C.AtUnixMs);
            Shared.StartupEntries.clone_from(&Startup.Entries);
            Shared.StartupChanges.clone_from(&Startup.Changes);
            Shared.StartupStatus.clone_from(&Startup.Status);
            Shared.Revision += 1;
            LastStartup = Instant::now();
            Changed = true;
        }
        let (Inspect, Request, Pins, Images) = {
            let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            let Inspect = Shared.InspectRequest.take();
            let Request = Shared.HistoryRequest.take();
            let Pins = if Shared.PinsDirty {
                Shared.PinsDirty = false;
                Some(Shared.PinnedPaths.clone())
            } else {
                None
            };
            if Shared.Images.len() >= 128 {
                Shared.ImageQueue.clear();
            }
            let Images: Vec<_> = (0..2)
                .filter_map(|_| Shared.ImageQueue.pop_front())
                .collect();
            (Inspect, Request, Pins, Images)
        };
        if let Some((Identity, Path)) = Inspect {
            let Details = crate::metadata::Inspect(Identity, &Path);
            let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            if Shared.Images.len() < 128 {
                Shared
                    .Images
                    .insert(Path.to_lowercase(), Details.Image.clone());
            }
            Shared.Details = Some(Details);
            Shared.Revision += 1;
            Changed = true;
        }
        for Path in Images {
            let Image = crate::metadata::ReadImage(&Path);
            let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            if Shared.Images.len() < 128 {
                Shared.Images.insert(Path.to_lowercase(), Image);
                Shared.Revision += 1;
                Changed = true;
            }
        }
        if let Some(Pins) = Pins {
            if let Err(Error) = crate::storage::SavePins(&PinFile, &Pins) {
                State.lock().unwrap_or_else(|E| E.into_inner()).WorkerStatus = Error;
            }
        }
        if LastSave.elapsed() >= Duration::from_secs(60) {
            let (Batch, Findings) = {
                let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
                let Batch: Vec<_> = Shared
                    .History
                    .Series
                    .iter()
                    .map(|(Key, Values)| {
                        (
                            *Key,
                            Values
                                .iter()
                                .filter(|P| P.UnixMs > LastSavedUnix)
                                .copied()
                                .collect::<Vec<_>>(),
                        )
                    })
                    .filter(|(_, Values)| !Values.is_empty())
                    .collect();
                let Findings: Vec<_> = Shared.History.Trends.iter().filter(|(Key, Trend)| !Key.IsApplication && Trend.Sustained && !GrowthReported.contains(*Key))
                    .filter_map(|(Key, _)| Snapshot.Processes.iter().find(|P| P.Identity == Key.Identity).map(|P| ObservationEvent {
                        UnixMs: UnixMs(), Kind: "Rising private-memory baseline".into(), Title: P.Name.to_string(),
                        Detail: "Minute-level memory floors rose across three five-minute windows without membership changes. Growth pattern observed; a memory leak is not proven. Workload and caching remain possible causes.".into(),
                        Target: Some(*Key), Application: Some(P.Application), Finding: true,
                    })).collect();
                for Event in &Findings {
                    Shared.Events.Add(Event.clone());
                    if let Some(Key) = Event.Target {
                        GrowthReported.insert(Key);
                    }
                }
                GrowthReported.retain(|Key| Shared.History.Series.contains_key(Key));
                (Batch, Findings)
            };
            PendingEvents.extend(Findings);
            if let Some(Database) = Store.as_mut() {
                let Result = Database.Save(&Snapshot, &Batch, &PendingEvents, UnixMs());
                let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
                Shared.HistoryStatus = match Result {
                    Ok(()) => {
                        PendingEvents.clear();
                        LastSavedUnix = UnixMs().saturating_sub(1000);
                        if Snapshot.Complete {
                            let Live = Snapshot
                                .Processes
                                .iter()
                                .map(|P| SeriesKey {
                                    Identity: P.Identity,
                                    IsApplication: false,
                                })
                                .chain(Snapshot.Applications.iter().map(|A| SeriesKey {
                                    Identity: A.Identity,
                                    IsApplication: true,
                                }))
                                .collect();
                            Shared.History.RetirePersisted(&Live, LastSavedUnix);
                        }
                        Database.Status.clone()
                    }
                    Err(Error) => {
                        format!("History write deferred: {Error}; live monitoring continues")
                    }
                };
                Shared.Revision += 1;
            }
            PendingEvents.truncate(512);
            LastSave = Instant::now();
            Changed = true;
        }
        if let Some(Request) = Request {
            let Result = Store
                .as_ref()
                .map(|Database| Database.Read(&Request))
                .unwrap_or_else(|| Err("Disk history unavailable".into()));
            let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            Shared.HistoryResult = Result.unwrap_or_else(|Error| HistoryResult {
                Serial: Request.Serial,
                Status: Error,
                ..Default::default()
            });
            Shared.Revision += 1;
            Changed = true;
        }
        if Changed {
            let Window = NotificationWindow.load(Ordering::Acquire);
            if Window != 0 {
                unsafe {
                    PostMessageW(Window as HWND, DATA_READY, 0, 0);
                }
            }
        }
        let mut Handles = vec![WakeEvent as HANDLE];
        Handles.extend(
            Startup
                .NotificationHandles()
                .into_iter()
                .map(|H| H as HANDLE),
        );
        let mut Wait = Duration::from_secs(5).saturating_sub(LastFull.elapsed());
        if !Watched.is_empty() {
            Wait = Wait.min(Duration::from_secs(1).saturating_sub(LastWatch.elapsed()));
        }
        Wait = Wait.min(Duration::from_secs(30).saturating_sub(LastStartup.elapsed()));
        if !State
            .lock()
            .unwrap_or_else(|E| E.into_inner())
            .ImageQueue
            .is_empty()
        {
            Wait = Wait.min(Duration::from_millis(250));
        }
        let Result = unsafe {
            WaitForMultipleObjects(
                Handles.len() as u32,
                Handles.as_ptr(),
                0,
                Wait.as_millis().clamp(1, 5000) as u32,
            )
        };
        if Result == u32::MAX {
            let mut Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            Shared.WorkerStatus = "A notification wait failed; using bounded reconciliation".into();
            Shared.Revision += 1;
            drop(Shared);
            std::thread::sleep(Duration::from_millis(1000));
        }
    }
    if let Some(Database) = Store.as_mut() {
        let Batch: Vec<_> = {
            let Shared = State.lock().unwrap_or_else(|E| E.into_inner());
            Shared
                .History
                .Series
                .iter()
                .map(|(Key, Values)| {
                    (
                        *Key,
                        Values
                            .iter()
                            .filter(|P| P.UnixMs > LastSavedUnix)
                            .copied()
                            .collect(),
                    )
                })
                .collect()
        };
        let _ = Database.Save(&Snapshot, &Batch, &PendingEvents, UnixMs());
    }
}
#[cfg(test)]
mod Tests {
    use super::*;
    #[test]
    fn OwnProcessHasLimitedQueryMemoryAndStableIdentity() {
        let Handle = QueryProcess(std::process::id()).unwrap();
        assert!(CreationTime(Handle.0).unwrap() > 0);
        let Memory = Memory(Handle.0).unwrap();
        assert!(Memory.PrivateBytes > 0);
        assert!(Memory.PrivateResidentBytes.is_some());
    }
    #[test]
    fn LiveSnapshotContainsThisProcessAndDenialsArePartial() {
        let Snapshot = FullSnapshot(1, 0);
        assert!(Snapshot.Complete);
        assert!(
            Snapshot
                .Processes
                .iter()
                .any(|Process| Process.Identity.Pid == std::process::id()
                    && Process.Memory.is_some())
        );
        assert!(QueryProcess(u32::MAX).is_none());
        assert!(Snapshot.System.CommitLimitBytes >= Snapshot.System.CommitBytes);
    }
    #[test]
    fn WatchingAnApplicationDoesNotGiveEveryHelperAnHourOfRawSamples() {
        let State = Arc::new(Mutex::new(SharedState::default()));
        let Root = ProcessIdentity {
            Pid: 100,
            CreationTime: 1000,
            Observation: 0,
        };
        let Processes = (0..61)
            .map(|I| ProcessRecord {
                Identity: ProcessIdentity {
                    Pid: 100 + I,
                    CreationTime: 1000 + I as u64,
                    Observation: 0,
                },
                ParentPid: 100,
                Name: "Fixture.exe".into(),
                Path: None,
                Memory: Some(MemoryCounters {
                    PrivateBytes: 1024,
                    PrivateResidentBytes: Some(512),
                    ..Default::default()
                }),
                SampledAtMs: 0,
                Threads: 1,
                HasWindow: I == 0,
                Parent: if I == 0 { None } else { Some(Root) },
                Application: Root,
            })
            .collect::<Vec<_>>();
        let App = ApplicationRecord {
            Identity: Root,
            Name: "Fixture.exe".into(),
            Path: None,
            AnchorObserved: true,
            Members: Processes.iter().map(|P| P.Identity).collect(),
            PrivateBytes: Some(61 * 1024),
            PrivateResidentBytes: Some(61 * 512),
            KnownMemoryCount: 61,
            KnownResidentCount: 61,
        };
        let AppKey = SeriesKey {
            Identity: Root,
            IsApplication: true,
        };
        let Watched = [AppKey].into_iter().collect();
        let mut Snapshot = Arc::new(Snapshot {
            Processes,
            Applications: vec![App],
            Complete: true,
            ..Default::default()
        });
        for Tick in 0..=3600 {
            let Current = Arc::make_mut(&mut Snapshot);
            Current.ObservedAtMs = Tick * 1000;
            for P in &mut Current.Processes {
                P.SampledAtMs = Tick * 1000;
            }
            Publish(&State, Arc::clone(&Snapshot), &Watched, true);
        }
        let Shared = State.lock().unwrap();
        assert_eq!(
            Shared.History.Series[&AppKey].len(),
            crate::history::WATCH_POINTS
        );
        for P in &Snapshot.Processes {
            assert_eq!(
                Shared.History.Series[&SeriesKey {
                    Identity: P.Identity,
                    IsApplication: false
                }]
                    .len(),
                crate::history::NORMAL_POINTS
            );
        }
        assert!(
            Shared.History.AllocatedBytes() < 2 * 1024 * 1024,
            "group watch should not allocate a large raw ring for every member"
        );
    }
}
