use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, SHGetKnownFolderPath,
};

const MAX_STARTUP_ENTRIES: usize = 512;
const MAX_STARTUP_BYTES: usize = 512 * 1024;

fn EntryBytes(Entry: &StartupEntry) -> usize {
    Entry.Name.len() + Entry.Source.len() + Entry.Target.len()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartupEntry {
    pub Name: String,
    pub Source: String,
    pub Target: String,
    pub FileRevision: Option<(u64, u64)>,
}

impl StartupEntry {
    pub fn Key(&self) -> String {
        format!("{}\u{0}{}", self.Source, self.Name)
    }
}

#[derive(Clone, Debug)]
pub struct StartupChange {
    pub AtUnixMs: u64,
    pub Kind: &'static str,
    pub Entry: StartupEntry,
}

fn CompareEntries(
    Previous: Option<&BTreeMap<String, StartupEntry>>,
    Current: &BTreeMap<String, StartupEntry>,
    UnixMs: u64,
) -> Vec<StartupChange> {
    let Some(Previous) = Previous else {
        return Vec::new();
    };
    let mut Changes = Vec::new();
    for (Key, Entry) in Current {
        let Kind = match Previous.get(Key) {
            None => Some("Added"),
            Some(Old) if Old != Entry => Some("Changed"),
            _ => None,
        };
        if let Some(Kind) = Kind {
            Changes.push(StartupChange {
                AtUnixMs: UnixMs,
                Kind,
                Entry: Entry.clone(),
            });
        }
    }
    for (Key, Entry) in Previous {
        if !Current.contains_key(Key) {
            Changes.push(StartupChange {
                AtUnixMs: UnixMs,
                Kind: "Removed",
                Entry: Entry.clone(),
            });
        }
    }
    Changes
}

struct RegistryWatch {
    Key: HKEY,
    Event: HANDLE,
}
impl Drop for RegistryWatch {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.Key);
            CloseHandle(self.Event);
        }
    }
}

pub struct StartupMonitor {
    RegistryWatches: Vec<RegistryWatch>,
    DirectoryWatches: Vec<HANDLE>,
    Folders: Vec<(String, std::path::PathBuf)>,
    Previous: BTreeMap<String, StartupEntry>,
    Initialized: bool,
    pub Entries: Vec<StartupEntry>,
    pub Changes: VecDeque<StartupChange>,
    pub Status: String,
    RepairNotifications: bool,
}

impl Drop for StartupMonitor {
    fn drop(&mut self) {
        for Event in &self.DirectoryWatches {
            unsafe {
                FindCloseChangeNotification(*Event);
            }
        }
    }
}

fn Wide(Text: &str) -> Vec<u16> {
    Text.encode_utf16().chain(Some(0)).collect()
}

fn Locations() -> Vec<(HKEY, u32, String, String)> {
    let mut Result = Vec::new();
    for (Hive, HiveName) in [(HKEY_CURRENT_USER, "HKCU"), (HKEY_LOCAL_MACHINE, "HKLM")] {
        // HKCU\Software\...\Run is shared by WOW64, unlike HKLM\Software.
        // Reading it twice would invent duplicate registrations and changes.
        let Views = if Hive == HKEY_CURRENT_USER {
            vec![(0, "shared")]
        } else {
            vec![(KEY_WOW64_64KEY, "64-bit"), (KEY_WOW64_32KEY, "32-bit")]
        };
        for (View, ViewName) in Views {
            for Leaf in ["Run", "RunOnce"] {
                let Path = format!("Software\\Microsoft\\Windows\\CurrentVersion\\{Leaf}");
                Result.push((
                    Hive,
                    View,
                    Path.clone(),
                    format!("{HiveName}\\{Path} ({ViewName})"),
                ));
            }
        }
    }
    Result
}

impl Default for StartupMonitor {
    fn default() -> Self {
        Self::New()
    }
}

impl StartupMonitor {
    pub fn New() -> Self {
        let mut Monitor = Self {
            RegistryWatches: Vec::new(),
            DirectoryWatches: Vec::new(),
            Folders: Vec::new(),
            Previous: BTreeMap::new(),
            Initialized: false,
            Entries: Vec::new(),
            Changes: VecDeque::new(),
            Status: String::new(),
            RepairNotifications: false,
        };
        for (Hive, View, Path, _) in Locations() {
            unsafe {
                let mut Key = null_mut();
                if RegOpenKeyExW(Hive, Wide(&Path).as_ptr(), 0, KEY_NOTIFY | View, &mut Key) == 0 {
                    let Event = CreateEventW(null(), 1, 0, null());
                    if !Event.is_null()
                        && RegNotifyChangeKeyValue(
                            Key,
                            0,
                            REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
                            Event,
                            1,
                        ) == 0
                    {
                        Monitor.RegistryWatches.push(RegistryWatch { Key, Event });
                    } else {
                        RegCloseKey(Key);
                        if !Event.is_null() {
                            CloseHandle(Event);
                        }
                    }
                }
            }
        }
        for (Id, Name) in [
            (&FOLDERID_Startup, "User startup folder"),
            (&FOLDERID_CommonStartup, "Common startup folder"),
        ] {
            unsafe {
                let mut RawPath = null_mut();
                if SHGetKnownFolderPath(Id, 0, null_mut(), &mut RawPath) >= 0 && !RawPath.is_null()
                {
                    let mut Length = 0;
                    while *RawPath.add(Length) != 0 && Length < 32768 {
                        Length += 1;
                    }
                    let Path = std::path::PathBuf::from(OsString::from_wide(
                        std::slice::from_raw_parts(RawPath, Length),
                    ));
                    CoTaskMemFree(RawPath.cast());
                    // Never probe a redirected network folder in the baseline collector.
                    if !Path.to_string_lossy().starts_with("\\\\") {
                        let Event = FindFirstChangeNotificationW(
                            Wide(&Path.to_string_lossy()).as_ptr(),
                            0,
                            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
                        );
                        if Event != INVALID_HANDLE_VALUE {
                            Monitor.DirectoryWatches.push(Event);
                        }
                        Monitor.Folders.push((Name.to_string(), Path));
                    }
                }
            }
        }
        Monitor
    }

    pub fn HasNotification(&mut self) -> bool {
        let mut Changed = false;
        for Watch in &self.RegistryWatches {
            unsafe {
                if WaitForSingleObject(Watch.Event, 0) == WAIT_OBJECT_0 {
                    Changed = true;
                    // Re-arm before re-reading to avoid an unobserved change window.
                    ResetEvent(Watch.Event);
                    if RegNotifyChangeKeyValue(
                        Watch.Key,
                        0,
                        REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
                        Watch.Event,
                        1,
                    ) != 0
                    {
                        self.RepairNotifications = true;
                    }
                }
            }
        }
        for Event in &self.DirectoryWatches {
            unsafe {
                if WaitForSingleObject(*Event, 0) == WAIT_OBJECT_0 {
                    Changed = true;
                    if FindNextChangeNotification(*Event) == 0 {
                        self.RepairNotifications = true;
                    }
                }
            }
        }
        Changed
    }

    pub fn NotificationHandles(&self) -> Vec<usize> {
        self.RegistryWatches
            .iter()
            .map(|W| W.Event as usize)
            .chain(self.DirectoryWatches.iter().map(|H| *H as usize))
            .take(62)
            .collect()
    }

    pub fn Refresh(&mut self, UnixMs: u64) {
        if self.RepairNotifications {
            let mut Replacement = Self::New();
            std::mem::swap(&mut self.RegistryWatches, &mut Replacement.RegistryWatches);
            std::mem::swap(
                &mut self.DirectoryWatches,
                &mut Replacement.DirectoryWatches,
            );
            self.RepairNotifications = false;
        }
        let mut Current = BTreeMap::new();
        let mut Failed = 0;
        let mut BytesRead = 0usize;
        let mut OverLimit = false;
        for (Hive, View, Path, Source) in Locations() {
            unsafe {
                let mut Key = null_mut();
                let Result = RegOpenKeyExW(
                    Hive,
                    Wide(&Path).as_ptr(),
                    0,
                    KEY_QUERY_VALUE | View,
                    &mut Key,
                );
                if Result == 2 {
                    continue;
                }
                if Result != 0 {
                    Failed += 1;
                    // A denied source is unknown; preserve its last known entries.
                    Current.extend(
                        self.Previous
                            .iter()
                            .filter(|(_, Entry)| Entry.Source == Source)
                            .map(|(Key, Entry)| (Key.clone(), Entry.clone())),
                    );
                    continue;
                }
                let mut SourceEntries = BTreeMap::new();
                for Index in 0..4096 {
                    let mut Name = [0u16; 16384];
                    let mut NameLength = Name.len() as u32;
                    let mut Bytes = vec![0u8; 65536];
                    let mut ByteLength = Bytes.len() as u32;
                    let mut Kind = 0;
                    let Result = RegEnumValueW(
                        Key,
                        Index,
                        Name.as_mut_ptr(),
                        &mut NameLength,
                        null(),
                        &mut Kind,
                        Bytes.as_mut_ptr(),
                        &mut ByteLength,
                    );
                    if Result == ERROR_NO_MORE_ITEMS {
                        break;
                    }
                    if Result != 0 {
                        Failed += 1;
                        SourceEntries.extend(
                            self.Previous
                                .iter()
                                .filter(|(_, Entry)| Entry.Source == Source)
                                .map(|(Key, Entry)| (Key.clone(), Entry.clone())),
                        );
                        break;
                    }
                    if Kind != REG_SZ && Kind != REG_EXPAND_SZ {
                        continue;
                    }
                    let Words: Vec<u16> = Bytes[..ByteLength as usize]
                        .chunks_exact(2)
                        .map(|Chunk| u16::from_le_bytes([Chunk[0], Chunk[1]]))
                        .take_while(|Value| *Value != 0)
                        .collect();
                    let Entry = StartupEntry {
                        Name: String::from_utf16_lossy(&Name[..NameLength as usize]),
                        Source: Source.clone(),
                        Target: String::from_utf16_lossy(&Words),
                        FileRevision: None,
                    };
                    BytesRead = BytesRead.saturating_add(EntryBytes(&Entry));
                    if Current.len() + SourceEntries.len() >= MAX_STARTUP_ENTRIES
                        || BytesRead > MAX_STARTUP_BYTES
                    {
                        OverLimit = true;
                        break;
                    }
                    SourceEntries.insert(Entry.Key(), Entry);
                }
                RegCloseKey(Key);
                Current.extend(SourceEntries);
            }
            if OverLimit {
                break;
            }
        }
        if OverLimit {
            self.Status = "Startup inventory exceeds the 512-entry / 512-KiB collection budget; previous inventory retained without inferring removals.".to_string();
            return;
        }
        for (Source, Folder) in &self.Folders {
            match std::fs::read_dir(Folder) {
                Ok(Entries) => {
                    for File in Entries.take(4096) {
                        let Ok(File) = File else {
                            Failed += 1;
                            Current.extend(
                                self.Previous
                                    .iter()
                                    .filter(|(_, Entry)| Entry.Source == *Source)
                                    .map(|(Key, Entry)| (Key.clone(), Entry.clone())),
                            );
                            continue;
                        };
                        let Name = File.file_name().to_string_lossy().to_string();
                        if Name.eq_ignore_ascii_case("desktop.ini") {
                            continue;
                        }
                        let Revision = File
                            .metadata()
                            .ok()
                            .map(|Metadata| (Metadata.last_write_time(), Metadata.file_size()));
                        let mut Entry = StartupEntry {
                            Name,
                            Source: Source.clone(),
                            Target: File.path().to_string_lossy().to_string(),
                            FileRevision: Revision,
                        };
                        if Entry.FileRevision.is_none() {
                            Failed += 1;
                            Entry.FileRevision = self
                                .Previous
                                .get(&Entry.Key())
                                .and_then(|Previous| Previous.FileRevision);
                        }
                        BytesRead = BytesRead.saturating_add(EntryBytes(&Entry));
                        if Current.len() >= MAX_STARTUP_ENTRIES || BytesRead > MAX_STARTUP_BYTES {
                            OverLimit = true;
                            break;
                        }
                        Current.insert(Entry.Key(), Entry);
                    }
                }
                Err(Error) if Error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    Failed += 1;
                    Current.extend(
                        self.Previous
                            .iter()
                            .filter(|(_, Entry)| Entry.Source == *Source)
                            .map(|(Key, Entry)| (Key.clone(), Entry.clone())),
                    );
                }
            }
            if OverLimit {
                break;
            }
        }
        if OverLimit {
            self.Status = "Startup inventory exceeds the collection budget; previous inventory retained without inferring removals.".to_string();
            return;
        }
        for Change in CompareEntries(self.Initialized.then_some(&self.Previous), &Current, UnixMs) {
            self.Changes.push_front(Change);
        }
        self.Changes.truncate(256);
        let mut ChangeBytes: usize = self
            .Changes
            .iter()
            .map(|Change| EntryBytes(&Change.Entry))
            .sum();
        while ChangeBytes > 256 * 1024 {
            if let Some(Change) = self.Changes.pop_back() {
                ChangeBytes -= EntryBytes(&Change.Entry);
            } else {
                break;
            }
        }
        self.Entries = Current.values().cloned().collect();
        self.Previous = Current;
        self.Initialized = true;
        self.Status = if Failed == 0 {
            "Run / RunOnce (both views) and local startup folders. Baseline entries are first observed, not newly registered.".to_string()
        } else {
            format!(
                "{Failed} startup sources unavailable or partial; last known entries retained. Scheduled tasks and services are outside this version's startup coverage."
            )
        };
    }
}

#[cfg(test)]
mod Tests {
    use super::*;
    fn Entry(Name: &str, Target: &str) -> StartupEntry {
        StartupEntry {
            Name: Name.to_string(),
            Target: Target.to_string(),
            Source: "Test source".to_string(),
            FileRevision: None,
        }
    }
    fn Entries(Values: Vec<StartupEntry>) -> BTreeMap<String, StartupEntry> {
        Values
            .into_iter()
            .map(|Entry| (Entry.Key(), Entry))
            .collect()
    }
    #[test]
    fn BaselineDoesNotInventNewRegistrations() {
        let Current = Entries(vec![Entry("Existing", "app.exe")]);
        assert!(CompareEntries(None, &Current, 1).is_empty());
        assert!(CompareEntries(Some(&Current), &Current, 2).is_empty());
    }
    #[test]
    fn SharedUserRegistryLocationsAreNotCountedTwice() {
        let Sources = Locations();
        assert_eq!(Sources.len(), 6);
        assert_eq!(
            Sources
                .iter()
                .filter(|(Hive, _, _, _)| *Hive == HKEY_CURRENT_USER)
                .count(),
            2
        );
        assert_eq!(
            Sources
                .iter()
                .filter(|(Hive, _, _, _)| *Hive == HKEY_LOCAL_MACHINE)
                .count(),
            4
        );
    }
    #[test]
    fn ShortcutMetadataChangesAreVisibleWithoutExecutingTheShortcut() {
        let mut Old = Entry("Example.lnk", "C:\\Startup\\Example.lnk");
        Old.FileRevision = Some((100, 20));
        let mut New = Old.clone();
        New.FileRevision = Some((200, 20));
        let Changes = CompareEntries(Some(&Entries(vec![Old])), &Entries(vec![New]), 300);
        assert_eq!(Changes.len(), 1);
        assert_eq!(Changes[0].Kind, "Changed");
    }
    #[test]
    fn EntryChangesKeepSourceAndObservationTime() {
        let Previous = Entries(vec![
            Entry("Change", "old.exe"),
            Entry("Remove", "remove.exe"),
        ]);
        let Current = Entries(vec![Entry("Change", "new.exe"), Entry("Add", "new.exe")]);
        let Changes = CompareEntries(Some(&Previous), &Current, 100);
        assert_eq!(Changes.len(), 3);
        assert!(
            Changes
                .iter()
                .any(|Change| Change.Kind == "Added" && Change.Entry.Name == "Add")
        );
        assert!(
            Changes
                .iter()
                .any(|Change| Change.Kind == "Changed" && Change.Entry.Target == "new.exe")
        );
        assert!(
            Changes
                .iter()
                .any(|Change| Change.Kind == "Removed" && Change.Entry.Name == "Remove")
        );
        assert!(
            Changes
                .iter()
                .all(|Change| Change.AtUnixMs == 100 && Change.Entry.Source == "Test source")
        );
    }
}
