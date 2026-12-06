//! Bounded, local history using Windows' SQLite DLL. All I/O stays on the collector.
use crate::events::ObservationEvent;
use crate::history::{Sample, SeriesKey};
use crate::model::Snapshot;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

type Db = *mut c_void;
type Stmt = *mut c_void;
pub const BUCKET_MEMBERSHIP: u8 = 1;
pub const BUCKET_INCOMPLETE: u8 = 2;
pub const LEGACY_INCOMPLETE: u8 = 4;
struct Api {
    Library: HMODULE,
    Open: unsafe extern "C" fn(*const c_char, *mut Db, i32, *const c_char) -> i32,
    Close: unsafe extern "C" fn(Db) -> i32,
    Exec: unsafe extern "C" fn(
        Db,
        *const c_char,
        *const c_void,
        *mut c_void,
        *mut *mut c_char,
    ) -> i32,
    Prepare: unsafe extern "C" fn(Db, *const c_char, i32, *mut Stmt, *mut *const c_char) -> i32,
    Finalize: unsafe extern "C" fn(Stmt) -> i32,
    Reset: unsafe extern "C" fn(Stmt) -> i32,
    Clear: unsafe extern "C" fn(Stmt) -> i32,
    Step: unsafe extern "C" fn(Stmt) -> i32,
    BindInt: unsafe extern "C" fn(Stmt, i32, i64) -> i32,
    BindText: unsafe extern "C" fn(Stmt, i32, *const c_char, i32, *const c_void) -> i32,
    BindNull: unsafe extern "C" fn(Stmt, i32) -> i32,
    ColumnInt: unsafe extern "C" fn(Stmt, i32) -> i64,
    ColumnText: unsafe extern "C" fn(Stmt, i32) -> *const u8,
    ColumnType: unsafe extern "C" fn(Stmt, i32) -> i32,
    Error: unsafe extern "C" fn(Db) -> *const c_char,
}
impl Drop for Api {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.Library);
        }
    }
}
impl Api {
    fn Load() -> Result<Self, String> {
        unsafe fn Symbol<T: Copy>(Library: HMODULE, Name: &[u8]) -> Result<T, String> {
            let Function = unsafe { GetProcAddress(Library, Name.as_ptr()) }
                .ok_or("Windows SQLite API is unavailable")?;
            Ok(unsafe { std::mem::transmute_copy(&Function) })
        }
        let Name: Vec<u16> = "winsqlite3.dll\0".encode_utf16().collect();
        let Library =
            unsafe { LoadLibraryExW(Name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if Library.is_null() {
            return Err("Windows SQLite is unavailable; session history remains active".into());
        }
        let Result = (|| unsafe {
            Ok(Self {
                Library,
                Open: Symbol(Library, b"sqlite3_open_v2\0")?,
                Close: Symbol(Library, b"sqlite3_close\0")?,
                Exec: Symbol(Library, b"sqlite3_exec\0")?,
                Prepare: Symbol(Library, b"sqlite3_prepare_v2\0")?,
                Finalize: Symbol(Library, b"sqlite3_finalize\0")?,
                Reset: Symbol(Library, b"sqlite3_reset\0")?,
                Clear: Symbol(Library, b"sqlite3_clear_bindings\0")?,
                Step: Symbol(Library, b"sqlite3_step\0")?,
                BindInt: Symbol(Library, b"sqlite3_bind_int64\0")?,
                BindText: Symbol(Library, b"sqlite3_bind_text\0")?,
                BindNull: Symbol(Library, b"sqlite3_bind_null\0")?,
                ColumnInt: Symbol(Library, b"sqlite3_column_int64\0")?,
                ColumnText: Symbol(Library, b"sqlite3_column_text\0")?,
                ColumnType: Symbol(Library, b"sqlite3_column_type\0")?,
                Error: Symbol(Library, b"sqlite3_errmsg\0")?,
            })
        })();
        if Result.is_err() {
            unsafe {
                FreeLibrary(Library);
            }
        }
        Result
    }
}

struct Statement<'a> {
    Raw: Stmt,
    Database: &'a Storage,
}
impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.Database.Api.Finalize)(self.Raw);
        }
    }
}
impl Statement<'_> {
    fn Int(&self, Index: i32, Value: i64) {
        unsafe {
            (self.Database.Api.BindInt)(self.Raw, Index, Value);
        }
    }
    fn Text(&self, Index: i32, Value: &str) {
        unsafe {
            (self.Database.Api.BindText)(
                self.Raw,
                Index,
                Value.as_ptr().cast(),
                Value.len() as i32,
                usize::MAX as *const c_void,
            );
        }
    }
    fn Optional(&self, Index: i32, Value: Option<u64>) {
        if let Some(Value) = Value {
            self.Int(Index, Value as i64);
        } else {
            unsafe {
                (self.Database.Api.BindNull)(self.Raw, Index);
            }
        }
    }
    fn Next(&self) -> Result<bool, String> {
        match unsafe { (self.Database.Api.Step)(self.Raw) } {
            100 => Ok(true),
            101 => Ok(false),
            _ => Err(self.Database.Error()),
        }
    }
    fn Reset(&self) {
        unsafe {
            (self.Database.Api.Reset)(self.Raw);
            (self.Database.Api.Clear)(self.Raw);
        }
    }
    fn Number(&self, Index: i32) -> i64 {
        unsafe { (self.Database.Api.ColumnInt)(self.Raw, Index) }
    }
    fn String(&self, Index: i32) -> String {
        let Pointer = unsafe { (self.Database.Api.ColumnText)(self.Raw, Index) };
        if Pointer.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(Pointer.cast()) }
                .to_string_lossy()
                .into_owned()
        }
    }
    fn OptionalNumber(&self, Index: i32) -> Option<u64> {
        (unsafe { (self.Database.Api.ColumnType)(self.Raw, Index) } != 5)
            .then(|| self.Number(Index) as u64)
    }
}

#[derive(Clone, Debug)]
pub struct HistoricalSeries {
    pub Id: i64,
    pub Name: String,
    pub Path: String,
    pub StartedUnixMs: u64,
    pub Pid: u32,
    pub CreationTime: u64,
    pub IsApplication: bool,
}
#[derive(Clone, Default)]
pub struct HistoryResult {
    pub Serial: u64,
    pub Series: Vec<HistoricalSeries>,
    pub Points: Vec<Sample>,
    pub Ranges: Vec<(u64, u64)>,
    pub Resolutions: Vec<u64>,
    pub Flags: Vec<u8>,
    pub Events: Vec<ObservationEvent>,
    pub Status: String,
}
#[derive(Clone)]
pub struct HistoryRequest {
    pub Serial: u64,
    pub Key: SeriesKey,
    pub Path: String,
    pub SeriesId: Option<i64>,
    pub SinceUnixMs: u64,
}

pub struct Storage {
    Api: Api,
    Database: Db,
    pub Recording: String,
    Series: HashMap<SeriesKey, i64>,
    pub Bytes: u64,
    pub Status: String,
    pub AllSeries: Vec<HistoricalSeries>,
}
impl Drop for Storage {
    fn drop(&mut self) {
        unsafe {
            (self.Api.Close)(self.Database);
        }
    }
}

impl Storage {
    pub fn Open(Path: &Path, Recording: String) -> Result<Self, String> {
        if let Some(Parent) = Path.parent() {
            std::fs::create_dir_all(Parent).map_err(|E| E.to_string())?;
        }
        let Api = Api::Load()?;
        let mut Database = null_mut();
        let File = CString::new(Path.to_string_lossy().as_bytes()).map_err(|E| E.to_string())?;
        if unsafe { (Api.Open)(File.as_ptr(), &mut Database, 2 | 4 | 0x8000, null()) } != 0 {
            if !Database.is_null() {
                unsafe {
                    (Api.Close)(Database);
                }
            }
            return Err("Local history database could not be opened".into());
        }
        let Store = Self {
            Api,
            Database,
            Recording,
            Series: HashMap::new(),
            Bytes: 0,
            Status: "Local history ready".into(),
            AllSeries: Vec::new(),
        };
        Store.Exec("PRAGMA busy_timeout=75; PRAGMA trusted_schema=OFF; PRAGMA auto_vacuum=INCREMENTAL; PRAGMA cache_size=-1024; PRAGMA mmap_size=0; PRAGMA max_page_count=32768; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=128; PRAGMA journal_size_limit=1048576; PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS Series(Id INTEGER PRIMARY KEY,Recording TEXT NOT NULL,Pid INTEGER NOT NULL,Creation INTEGER NOT NULL,IsApp INTEGER NOT NULL,Path TEXT NOT NULL,Name TEXT NOT NULL,Started INTEGER NOT NULL,UNIQUE(Recording,Pid,Creation,IsApp));
            CREATE INDEX IF NOT EXISTS SeriesPath ON Series(Path,IsApp,Started);
            CREATE TABLE IF NOT EXISTS Samples(SeriesId INTEGER NOT NULL,Bucket INTEGER NOT NULL,AtUnixMs INTEGER NOT NULL,PrivateBytes INTEGER NOT NULL,Resident INTEGER,Processes INTEGER NOT NULL,Composition INTEGER NOT NULL,Complete INTEGER NOT NULL,Minimum INTEGER NOT NULL,Maximum INTEGER NOT NULL,Resolution INTEGER NOT NULL,PRIMARY KEY(SeriesId,Bucket));
            CREATE INDEX IF NOT EXISTS SamplesTime ON Samples(AtUnixMs);
            CREATE TABLE IF NOT EXISTS SampleFlags(SeriesId INTEGER NOT NULL,Bucket INTEGER NOT NULL,Flags INTEGER NOT NULL,PRIMARY KEY(SeriesId,Bucket));
            CREATE TABLE IF NOT EXISTS Events(Id INTEGER PRIMARY KEY,Recording TEXT NOT NULL,AtUnixMs INTEGER NOT NULL,Kind TEXT NOT NULL,Title TEXT NOT NULL,Detail TEXT NOT NULL,Pid INTEGER,Creation INTEGER,IsApp INTEGER,AppPid INTEGER,AppCreation INTEGER,Finding INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS EventsTime ON Events(AtUnixMs);")?;
        Ok(Store)
    }
    pub fn Register(&mut self, Snapshot: &Snapshot, At: u64) -> Result<(), String> {
        let Keys: Vec<_> = Snapshot
            .Processes
            .iter()
            .filter(|P| P.Identity.IsStable())
            .map(|P| {
                (
                    SeriesKey {
                        Identity: P.Identity,
                        IsApplication: false,
                    },
                    P.Path.as_deref().unwrap_or(""),
                    P.Name.as_ref(),
                )
            })
            .chain(
                Snapshot
                    .Applications
                    .iter()
                    .filter(|A| A.Identity.IsStable())
                    .map(|A| {
                        (
                            SeriesKey {
                                Identity: A.Identity,
                                IsApplication: true,
                            },
                            A.Path.as_deref().unwrap_or(""),
                            A.Name.as_ref(),
                        )
                    }),
            )
            .filter(|(Key, _, _)| !self.Series.contains_key(Key))
            .collect();
        if Keys.is_empty() {
            return Ok(());
        }
        self.Exec("BEGIN IMMEDIATE")?;
        let Result = (|| {
            for (Key, Path, Name) in Keys {
                self.SeriesId(Key, Path, Name, At)?;
            }
            Ok(())
        })();
        match Result {
            Ok(()) => self.Exec("COMMIT")?,
            Err(Error) => {
                let _ = self.Exec("ROLLBACK");
                self.Series.clear();
                return Err(Error);
            }
        }
        if self.Series.len() > 4096 {
            let Live: std::collections::HashSet<_> = Snapshot
                .Processes
                .iter()
                .map(|P| P.Identity)
                .chain(Snapshot.Applications.iter().map(|A| A.Identity))
                .collect();
            self.Series.retain(|Key, _| Live.contains(&Key.Identity));
        }
        self.AllSeries = self.ListSeries()?;
        Ok(())
    }
    fn Lookup(&self, Key: SeriesKey) -> Result<Option<i64>, String> {
        let Query = self.Prepare(
            "SELECT Id FROM Series WHERE Recording=? AND Pid=? AND Creation=? AND IsApp=?",
        )?;
        Query.Text(1, &self.Recording);
        Query.Int(2, Key.Identity.Pid as i64);
        Query.Int(3, Key.Identity.CreationTime as i64);
        Query.Int(4, Key.IsApplication as i64);
        Ok(if Query.Next()? {
            Some(Query.Number(0))
        } else {
            None
        })
    }
    pub fn ListSeries(&self) -> Result<Vec<HistoricalSeries>, String> {
        let Query = self.Prepare("SELECT Id,Name,Path,Started,Pid,Creation,IsApp FROM Series ORDER BY Started DESC,IsApp DESC LIMIT 512")?;
        let mut Results = Vec::new();
        while Query.Next()? {
            Results.push(HistoricalSeries {
                Id: Query.Number(0),
                Name: Query.String(1),
                Path: Query.String(2),
                StartedUnixMs: Query.Number(3) as u64,
                Pid: Query.Number(4) as u32,
                CreationTime: Query.Number(5) as u64,
                IsApplication: Query.Number(6) != 0,
            });
        }
        Ok(Results)
    }
    fn Error(&self) -> String {
        unsafe { CStr::from_ptr((self.Api.Error)(self.Database)) }
            .to_string_lossy()
            .into_owned()
    }
    fn Exec(&self, Sql: &str) -> Result<(), String> {
        let Sql = CString::new(Sql).map_err(|E| E.to_string())?;
        if unsafe { (self.Api.Exec)(self.Database, Sql.as_ptr(), null(), null_mut(), null_mut()) }
            == 0
        {
            Ok(())
        } else {
            Err(self.Error())
        }
    }
    fn Prepare(&self, Sql: &str) -> Result<Statement<'_>, String> {
        let Sql = CString::new(Sql).map_err(|E| E.to_string())?;
        let mut Raw = null_mut();
        if unsafe { (self.Api.Prepare)(self.Database, Sql.as_ptr(), -1, &mut Raw, null_mut()) } == 0
        {
            Ok(Statement {
                Raw,
                Database: self,
            })
        } else {
            Err(self.Error())
        }
    }
    fn SeriesId(&mut self, Key: SeriesKey, Path: &str, Name: &str, At: u64) -> Result<i64, String> {
        if let Some(Id) = self.Series.get(&Key) {
            return Ok(*Id);
        }
        let Id = {
            let Query = self.Prepare("INSERT INTO Series(Recording,Pid,Creation,IsApp,Path,Name,Started) VALUES(?,?,?,?,?,?,?) ON CONFLICT(Recording,Pid,Creation,IsApp) DO NOTHING")?;
            Query.Text(1, &self.Recording);
            Query.Int(2, Key.Identity.Pid as i64);
            Query.Int(3, Key.Identity.CreationTime as i64);
            Query.Int(4, Key.IsApplication as i64);
            Query.Text(5, &Path.to_lowercase());
            Query.Text(6, Name);
            Query.Int(7, At as i64);
            Query.Next()?;
            let Query = self.Prepare(
                "SELECT Id FROM Series WHERE Recording=? AND Pid=? AND Creation=? AND IsApp=?",
            )?;
            Query.Text(1, &self.Recording);
            Query.Int(2, Key.Identity.Pid as i64);
            Query.Int(3, Key.Identity.CreationTime as i64);
            Query.Int(4, Key.IsApplication as i64);
            if !Query.Next()? {
                return Err("History identity was not saved".into());
            }
            Query.Number(0)
        };
        self.Series.insert(Key, Id);
        Ok(Id)
    }
    pub fn Save(
        &mut self,
        Snapshot: &Snapshot,
        Points: &[(SeriesKey, Vec<Sample>)],
        Events: &[ObservationEvent],
        Now: u64,
    ) -> Result<(), String> {
        self.Exec("BEGIN IMMEDIATE")?;
        let Result = (|| {
            for (Key, Values) in Points {
                let Identity = if Key.IsApplication {
                    Snapshot
                        .Applications
                        .iter()
                        .find(|A| A.Identity == Key.Identity)
                        .map(|A| (A.Path.as_deref().unwrap_or(""), A.Name.as_ref()))
                } else {
                    Snapshot
                        .Processes
                        .iter()
                        .find(|P| P.Identity == Key.Identity)
                        .map(|P| (P.Path.as_deref().unwrap_or(""), P.Name.as_ref()))
                };
                let Id = if let Some(Id) = self.Series.get(Key).copied().or(self.Lookup(*Key)?) {
                    Id
                } else if let Some((Path, Name)) = Identity {
                    self.SeriesId(*Key, Path, Name, Now)?
                } else {
                    continue;
                };
                let mut Buckets: BTreeMap<u64, (Sample, u64, u64, u8)> = BTreeMap::new();
                for Point in Values {
                    let Bucket = Point.UnixMs / 15_000 * 15_000;
                    Buckets
                        .entry(Bucket)
                        .and_modify(|Value| {
                            Value.1 = Value.1.min(Point.PrivateBytes);
                            Value.2 = Value.2.max(Point.PrivateBytes);
                            if Value.0.Composition != Point.Composition {
                                Value.3 |= BUCKET_MEMBERSHIP;
                            }
                            if !Point.Complete {
                                Value.3 |= BUCKET_INCOMPLETE;
                            }
                            Value.0 = *Point;
                        })
                        .or_insert((
                            *Point,
                            Point.PrivateBytes,
                            Point.PrivateBytes,
                            if Point.Complete { 0 } else { BUCKET_INCOMPLETE },
                        ));
                }
                // A companion table preserves compatibility with an older running
                // recorder. Complete describes the endpoint; flags describe the
                // rest of the bucket. Membership churn is not a missing counter.
                let FlagsQuery=self.Prepare("INSERT INTO SampleFlags SELECT ?1,?2,?3 | coalesce((SELECT (Composition!=?4) | CASE WHEN Complete=0 THEN CASE WHEN EXISTS(SELECT 1 FROM SampleFlags f WHERE f.SeriesId=?1 AND f.Bucket=?2) THEN 2 ELSE 4 END ELSE 0 END FROM Samples WHERE SeriesId=?1 AND Bucket=?2),0) WHERE true ON CONFLICT(SeriesId,Bucket) DO UPDATE SET Flags=SampleFlags.Flags | excluded.Flags")?;
                let Query = self.Prepare("INSERT INTO Samples VALUES(?,?,?,?,?,?,?,?,?,?,15000) ON CONFLICT(SeriesId,Bucket) DO UPDATE SET AtUnixMs=excluded.AtUnixMs,PrivateBytes=excluded.PrivateBytes,Resident=excluded.Resident,Processes=excluded.Processes,Composition=excluded.Composition,Complete=excluded.Complete,Minimum=min(Samples.Minimum,excluded.Minimum),Maximum=max(Samples.Maximum,excluded.Maximum)")?;
                for (Bucket, (Point, Minimum, Maximum, Flags)) in Buckets {
                    FlagsQuery.Int(1, Id);
                    FlagsQuery.Int(2, Bucket as i64);
                    FlagsQuery.Int(3, Flags as i64);
                    FlagsQuery.Int(4, Point.Composition as i64);
                    FlagsQuery.Next()?;
                    FlagsQuery.Reset();
                    Query.Int(1, Id);
                    Query.Int(2, Bucket as i64);
                    Query.Int(3, Point.UnixMs as i64);
                    Query.Int(4, Point.PrivateBytes as i64);
                    Query.Optional(5, Point.ResidentBytes);
                    Query.Int(6, Point.ProcessCount as i64);
                    Query.Int(7, Point.Composition as i64);
                    Query.Int(8, Point.Complete as i64);
                    Query.Int(9, Minimum as i64);
                    Query.Int(10, Maximum as i64);
                    Query.Next()?;
                    Query.Reset();
                }
            }
            let Query = self.Prepare("INSERT INTO Events(Recording,AtUnixMs,Kind,Title,Detail,Pid,Creation,IsApp,AppPid,AppCreation,Finding) VALUES(?,?,?,?,?,?,?,?,?,?,?)")?;
            for Event in Events {
                Query.Text(1, &self.Recording);
                Query.Int(2, Event.UnixMs as i64);
                Query.Text(3, &Event.Kind);
                Query.Text(4, &Event.Title);
                Query.Text(5, &Event.Detail.chars().take(2048).collect::<String>());
                Query.Optional(6, Event.Target.map(|Key| Key.Identity.Pid as u64));
                Query.Optional(7, Event.Target.map(|Key| Key.Identity.CreationTime));
                Query.Optional(8, Event.Target.map(|Key| Key.IsApplication as u64));
                Query.Optional(9, Event.Application.map(|Key| Key.Pid as u64));
                Query.Optional(10, Event.Application.map(|Key| Key.CreationTime));
                Query.Int(11, Event.Finding as i64);
                Query.Next()?;
                Query.Reset();
            }
            Ok(())
        })();
        match Result {
            Ok(()) => self.Exec("COMMIT")?,
            Err(Error) => {
                let _ = self.Exec("ROLLBACK");
                self.Series.clear();
                return Err(Error);
            }
        }
        self.Status =
            "Local history: 15s / 1m / 5m summaries · 7-day retention goal · 128 MiB database cap"
                .into();
        if let Err(Error) = self.Maintain(Now) {
            let _ = self.Exec("ROLLBACK");
            return Err(Error);
        }
        Ok(())
    }
    fn Maintain(&mut self, Now: u64) -> Result<(), String> {
        for (Age, Resolution) in [(3_600_000u64, 60_000u64), (86_400_000, 300_000)] {
            let Cutoff = Now.saturating_sub(Age);
            // Bounded groups per maintenance pass, preserving extrema. INSERT and
            // removal share one transaction so a partial compaction is not visible.
            self.Exec(&format!("BEGIN IMMEDIATE;
                INSERT OR REPLACE INTO SampleFlags
                    SELECT s.SeriesId,s.Bucket/{Resolution}*{Resolution},
                    max(coalesce(f.Flags,CASE WHEN s.Complete=0 THEN 4 ELSE 0 END)&1)
                    | max(coalesce(f.Flags,0)&2) | max(coalesce(f.Flags,CASE WHEN s.Complete=0 THEN 4 ELSE 0 END)&4)
                    | CASE WHEN min(s.Complete)=0 THEN 2 ELSE 0 END
                    | CASE WHEN min(s.Composition)!=max(s.Composition) THEN 1 ELSE 0 END
                    FROM Samples s LEFT JOIN SampleFlags f ON f.SeriesId=s.SeriesId AND f.Bucket=s.Bucket
                    JOIN (SELECT SeriesId,Bucket/{Resolution} AS Slot FROM Samples WHERE Resolution<{Resolution} AND AtUnixMs<{Cutoff} GROUP BY SeriesId,Slot LIMIT 1024) g
                    ON g.SeriesId=s.SeriesId AND g.Slot=s.Bucket/{Resolution}
                    GROUP BY s.SeriesId,s.Bucket/{Resolution};
                INSERT OR REPLACE INTO Samples SELECT s.SeriesId,s.Bucket/{Resolution}*{Resolution},max(s.AtUnixMs),
                    (SELECT p.PrivateBytes FROM Samples p WHERE p.SeriesId=s.SeriesId AND p.Bucket/{Resolution}=s.Bucket/{Resolution} ORDER BY p.AtUnixMs DESC LIMIT 1),
                    (SELECT p.Resident FROM Samples p WHERE p.SeriesId=s.SeriesId AND p.Bucket/{Resolution}=s.Bucket/{Resolution} ORDER BY p.AtUnixMs DESC LIMIT 1),
                    (SELECT p.Processes FROM Samples p WHERE p.SeriesId=s.SeriesId AND p.Bucket/{Resolution}=s.Bucket/{Resolution} ORDER BY p.AtUnixMs DESC LIMIT 1),
                    (SELECT p.Composition FROM Samples p WHERE p.SeriesId=s.SeriesId AND p.Bucket/{Resolution}=s.Bucket/{Resolution} ORDER BY p.AtUnixMs DESC LIMIT 1),
                    (SELECT p.Complete FROM Samples p WHERE p.SeriesId=s.SeriesId AND p.Bucket/{Resolution}=s.Bucket/{Resolution} ORDER BY p.AtUnixMs DESC LIMIT 1),min(s.Minimum),max(s.Maximum),{Resolution}
                    FROM Samples s JOIN (SELECT SeriesId,Bucket/{Resolution} AS Slot FROM Samples WHERE Resolution<{Resolution} AND AtUnixMs<{Cutoff} GROUP BY SeriesId,Slot LIMIT 1024) g
                    ON g.SeriesId=s.SeriesId AND g.Slot=s.Bucket/{Resolution}
                    GROUP BY s.SeriesId,s.Bucket/{Resolution};
                DELETE FROM Samples WHERE rowid IN (SELECT s.rowid FROM Samples s JOIN Samples c ON c.SeriesId=s.SeriesId AND c.Bucket=s.Bucket/{Resolution}*{Resolution} AND c.Resolution={Resolution} WHERE s.Resolution<{Resolution} AND s.AtUnixMs<{Cutoff} LIMIT 4096);
                COMMIT;"))?;
        }
        let Expire = Now.saturating_sub(7 * 86_400_000);
        self.Exec(&format!("DELETE FROM Samples WHERE rowid IN (SELECT rowid FROM Samples WHERE AtUnixMs<{Expire} LIMIT 4096);
            DELETE FROM Events WHERE Id IN (SELECT Id FROM Events WHERE AtUnixMs<{Expire} OR Id<(SELECT max(Id)-10000 FROM Events) LIMIT 4096);
            DELETE FROM Series WHERE Id IN (SELECT s.Id FROM Series s WHERE s.Started<{Expire} AND NOT EXISTS(SELECT 1 FROM Samples p WHERE p.SeriesId=s.Id) LIMIT 512);
            DELETE FROM SampleFlags WHERE rowid IN (SELECT f.rowid FROM SampleFlags f WHERE NOT EXISTS(SELECT 1 FROM Samples s WHERE s.SeriesId=f.SeriesId AND s.Bucket=f.Bucket) LIMIT 8192);
            PRAGMA incremental_vacuum(64); PRAGMA wal_checkpoint(TRUNCATE);"))?;
        let Query = self.Prepare("PRAGMA page_count")?;
        Query.Next()?;
        let Bytes = Query.Number(0) as u64 * 4096;
        drop(Query);
        self.Bytes = Bytes;
        if Bytes > 112 * 1024 * 1024 {
            self.Exec("DELETE FROM Samples WHERE rowid IN (SELECT rowid FROM Samples ORDER BY AtUnixMs LIMIT 8192); PRAGMA wal_checkpoint(TRUNCATE)")?;
            self.Status = "History budget pressure: oldest disk samples are being retired".into();
        }
        Ok(())
    }
    pub fn Read(&self, Request: &HistoryRequest) -> Result<HistoryResult, String> {
        let mut Result = HistoryResult {
            Serial: Request.Serial,
            ..Default::default()
        };
        let Query = self.Prepare("SELECT Id,Name,Started,Pid,IsApp,Creation,Path FROM Series WHERE Path=? AND IsApp=? ORDER BY Started DESC LIMIT 64")?;
        Query.Text(1, &Request.Path.to_lowercase());
        Query.Int(2, Request.Key.IsApplication as i64);
        while Query.Next()? {
            Result.Series.push(HistoricalSeries {
                Id: Query.Number(0),
                Name: Query.String(1),
                StartedUnixMs: Query.Number(2) as u64,
                Pid: Query.Number(3) as u32,
                IsApplication: Query.Number(4) != 0,
                CreationTime: Query.Number(5) as u64,
                Path: Query.String(6),
            });
        }
        let Id = Request.SeriesId.or(self.Lookup(Request.Key)?);
        if let Some(Id) = Id {
            let Query = self.Prepare("SELECT s.AtUnixMs,s.PrivateBytes,s.Resident,s.Processes,s.Composition,s.Complete,s.Minimum,s.Maximum,s.Resolution,coalesce(f.Flags,CASE WHEN s.Complete=0 THEN 4 ELSE 0 END) FROM Samples s LEFT JOIN SampleFlags f ON f.SeriesId=s.SeriesId AND f.Bucket=s.Bucket WHERE s.SeriesId=? AND s.AtUnixMs>=? ORDER BY s.AtUnixMs DESC LIMIT 4096")?;
            Query.Int(1, Id);
            Query.Int(2, Request.SinceUnixMs as i64);
            while Query.Next()? {
                let At = Query.Number(0) as u64;
                Result.Points.push(Sample {
                    AtMs: At,
                    UnixMs: At,
                    PrivateBytes: Query.Number(1) as u64,
                    ResidentBytes: Query.OptionalNumber(2),
                    ProcessCount: Query.Number(3) as u32,
                    Composition: Query.Number(4) as u64,
                    Complete: Query.Number(5) != 0,
                });
                Result
                    .Ranges
                    .push((Query.Number(6) as u64, Query.Number(7) as u64));
                Result.Resolutions.push(Query.Number(8) as u64);
                Result.Flags.push(Query.Number(9) as u8);
            }
            Result.Points.reverse();
            Result.Ranges.reverse();
            Result.Resolutions.reverse();
            Result.Flags.reverse();
            let Events = self.Prepare("SELECT e.AtUnixMs,e.Kind,e.Title,e.Detail,e.Finding FROM Events e JOIN Series s ON s.Id=? AND s.Recording=e.Recording
                WHERE e.AtUnixMs>=? AND ((e.Pid=s.Pid AND e.Creation=s.Creation AND e.IsApp=s.IsApp) OR (s.IsApp=1 AND e.AppPid=s.Pid AND e.AppCreation=s.Creation)) ORDER BY e.AtUnixMs DESC LIMIT 256")?;
            Events.Int(1, Id);
            Events.Int(2, Request.SinceUnixMs as i64);
            while Events.Next()? {
                Result.Events.push(ObservationEvent {
                    UnixMs: Events.Number(0) as u64,
                    Kind: Events.String(1),
                    Title: Events.String(2),
                    Detail: Events.String(3),
                    Target: Some(Request.Key),
                    Application: None,
                    Finding: Events.Number(4) != 0,
                });
            }
        }
        Result.Status =
            "Disk history is aggregated; bucket minimums and maximums are retained".into();
        Ok(Result)
    }
    pub fn HistoricalEvents(&self) -> Result<Vec<ObservationEvent>, String> {
        let Query = self.Prepare(
            "SELECT AtUnixMs,Kind,Title,Detail,Finding FROM Events ORDER BY Id DESC LIMIT 256",
        )?;
        let mut Events = Vec::new();
        while Query.Next()? {
            Events.push(ObservationEvent {
                UnixMs: Query.Number(0) as u64,
                Kind: Query.String(1),
                Title: Query.String(2),
                Detail: format!("Previous recording · {}", Query.String(3)),
                Target: None,
                Application: None,
                Finding: Query.Number(4) != 0,
            });
        }
        Ok(Events)
    }
}

pub fn LoadPins(Path: &Path) -> std::collections::HashSet<String> {
    if std::fs::metadata(Path).is_ok_and(|M| M.len() <= 32768) {
        std::fs::read_to_string(Path)
            .unwrap_or_default()
            .lines()
            .filter(|Line| !Line.is_empty())
            .take(16)
            .map(str::to_string)
            .collect()
    } else {
        Default::default()
    }
}
pub fn SavePins(Path: &Path, Pins: &std::collections::HashSet<String>) -> Result<(), String> {
    if let Some(Parent) = Path.parent() {
        std::fs::create_dir_all(Parent).map_err(|E| E.to_string())?;
    }
    let Text = Pins
        .iter()
        .take(16)
        .filter(|P| !P.contains(['\r', '\n']))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let Pending = Path.with_extension("pending");
    std::fs::write(&Pending, Text).map_err(|E| E.to_string())?;
    // MoveFileEx is an atomic replacement on the same volume.
    let A: Vec<u16> = Pending
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let B: Vec<u16> = Path
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(A.as_ptr(), B.as_ptr(), 1 | 8)
    } == 0
    {
        return Err("Pin settings could not be saved".into());
    }
    Ok(())
}

#[cfg(test)]
mod Tests {
    use super::*;
    use crate::model::{MemoryCounters, ProcessIdentity, ProcessRecord};
    #[test]
    fn DiskHistorySurvivesReopenKeepsExtremaAndSeparatesRecordings() {
        let Directory = std::env::temp_dir().join(format!(
            "TaskLens-HistoryTest-{}-{}",
            std::process::id(),
            crate::collector::UnixMs()
        ));
        std::fs::create_dir_all(&Directory).unwrap();
        let File = Directory.join("History.sqlite");
        let Key = SeriesKey {
            Identity: ProcessIdentity {
                Pid: 123,
                CreationTime: 100,
                Observation: 0,
            },
            IsApplication: false,
        };
        let Process = ProcessRecord {
            Identity: Key.Identity,
            ParentPid: 0,
            Name: "Example".into(),
            Path: Some("C:\\Example.exe".into()),
            Memory: Some(MemoryCounters::default()),
            SampledAtMs: 0,
            Threads: 1,
            HasWindow: false,
            Parent: None,
            Application: Key.Identity,
        };
        let Snapshot = Snapshot {
            Processes: vec![Process],
            Complete: true,
            ..Default::default()
        };
        let Now = crate::collector::UnixMs();
        let Point = |At, Bytes| Sample {
            AtMs: At,
            UnixMs: At,
            PrivateBytes: Bytes,
            ResidentBytes: Some(50),
            ProcessCount: 1,
            Composition: 100,
            Complete: true,
        };
        let Id;
        {
            let mut Store = Storage::Open(&File, "First recording".into()).unwrap();
            Store.Register(&Snapshot, Now).unwrap();
            Store
                .Save(
                    &Snapshot,
                    &[(
                        Key,
                        vec![
                            Point(Now - 1000, 100),
                            Point(Now - 500, 200),
                            Point(Now, 150),
                        ],
                    )],
                    &[],
                    Now,
                )
                .unwrap();
            let Request = HistoryRequest {
                Serial: 1,
                Key,
                Path: "C:\\EXAMPLE.EXE".into(),
                SeriesId: None,
                SinceUnixMs: 0,
            };
            let Result = Store.Read(&Request).unwrap();
            assert!(!Result.Points.is_empty());
            assert!(Result.Ranges.iter().any(|Range| Range.1 == 200));
            Id = Result.Series[0].Id;
        }
        {
            let Store = Storage::Open(&File, "Second recording".into()).unwrap();
            let Result = Store
                .Read(&HistoryRequest {
                    Serial: 2,
                    Key,
                    Path: "C:\\Example.exe".into(),
                    SeriesId: None,
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert!(
                Result.Points.is_empty(),
                "current recording must never silently blend a previous recording"
            );
            let Result = Store
                .Read(&HistoryRequest {
                    Serial: 3,
                    Key,
                    Path: "C:\\Example.exe".into(),
                    SeriesId: Some(Id),
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert_eq!(Result.Points.last().unwrap().PrivateBytes, 150);
        }
        // Only this test-owned, resolved directory is removed.
        let Resolved = Directory.canonicalize().unwrap();
        assert!(Resolved.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        std::fs::remove_dir_all(Resolved).unwrap();
    }
    #[test]
    fn AgingCompactsAcrossPassesWithoutLosingEarlierExtremaAndExpiresAtSevenDays() {
        let Directory = std::env::temp_dir().join(format!(
            "TaskLens-AgingTest-{}-{}",
            std::process::id(),
            crate::collector::UnixMs()
        ));
        let Key = SeriesKey {
            Identity: ProcessIdentity {
                Pid: 77,
                CreationTime: 100,
                Observation: 0,
            },
            IsApplication: false,
        };
        let Process = ProcessRecord {
            Identity: Key.Identity,
            ParentPid: 0,
            Name: "Test".into(),
            Path: Some("C:\\Test.exe".into()),
            Memory: None,
            SampledAtMs: 0,
            Threads: 1,
            HasWindow: false,
            Parent: None,
            Application: Key.Identity,
        };
        let Snapshot = Snapshot {
            Processes: vec![Process],
            Complete: true,
            ..Default::default()
        };
        let Base = crate::collector::UnixMs() / 300_000 * 300_000;
        let P = |Offset, Bytes, Complete| Sample {
            AtMs: Base + Offset,
            UnixMs: Base + Offset,
            PrivateBytes: Bytes,
            ResidentBytes: Some(10),
            ProcessCount: 1,
            Composition: 1,
            Complete,
        };
        {
            let mut Store =
                Storage::Open(&Directory.join("History.sqlite"), "Aging".into()).unwrap();
            Store.Register(&Snapshot, Base).unwrap();
            Store
                .Save(
                    &Snapshot,
                    &[(
                        Key,
                        vec![P(1000, 1000, true), P(16000, 20, false), P(31000, 30, true)],
                    )],
                    &[],
                    Base + 3_600_000 + 2000,
                )
                .unwrap();
            Store.Maintain(Base + 3_600_000 + 60_000).unwrap();
            let R = Store
                .Read(&HistoryRequest {
                    Serial: 1,
                    Key,
                    Path: "C:\\Test.exe".into(),
                    SeriesId: None,
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert_eq!(R.Points.len(), 1);
            assert_eq!(R.Ranges[0], (20, 1000));
            assert!(R.Points[0].Complete);
            assert_ne!(R.Flags[0] & BUCKET_INCOMPLETE, 0);
            assert_eq!(R.Flags[0] & LEGACY_INCOMPLETE, 0);
            Store.Maintain(Base + 86_400_000 + 300_000).unwrap();
            let R = Store
                .Read(&HistoryRequest {
                    Serial: 2,
                    Key,
                    Path: "C:\\Test.exe".into(),
                    SeriesId: None,
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert_eq!(R.Ranges[0], (20, 1000));
            assert_eq!(R.Resolutions[0], 300_000);
            Store.Maintain(Base + 8 * 86_400_000).unwrap();
            let R = Store
                .Read(&HistoryRequest {
                    Serial: 3,
                    Key,
                    Path: "C:\\Test.exe".into(),
                    SeriesId: None,
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert!(R.Points.is_empty());
        }
        let Resolved = Directory.canonicalize().unwrap();
        assert!(Resolved.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        std::fs::remove_dir_all(Resolved).unwrap();
    }
    #[test]
    fn MembershipChangesAndMissingCountersHaveSeparatePersistentFlags() {
        let Directory = std::env::temp_dir().join(format!(
            "TaskLens-CoverageTest-{}-{}",
            std::process::id(),
            crate::collector::UnixMs()
        ));
        let Key = SeriesKey {
            Identity: ProcessIdentity {
                Pid: 77,
                CreationTime: 100,
                Observation: 0,
            },
            IsApplication: false,
        };
        let Process = ProcessRecord {
            Identity: Key.Identity,
            ParentPid: 0,
            Name: "Test".into(),
            Path: Some("C:\\Test.exe".into()),
            Memory: None,
            SampledAtMs: 0,
            Threads: 1,
            HasWindow: false,
            Parent: None,
            Application: Key.Identity,
        };
        let Snapshot = Snapshot {
            Processes: vec![Process],
            Complete: true,
            ..Default::default()
        };
        let Base = crate::collector::UnixMs() / 300_000 * 300_000;
        let P = |Offset, Composition, Complete| Sample {
            AtMs: Base + Offset,
            UnixMs: Base + Offset,
            PrivateBytes: 100 + Offset,
            ResidentBytes: Some(10),
            ProcessCount: 1,
            Composition,
            Complete,
        };
        {
            let mut Store =
                Storage::Open(&Directory.join("History.sqlite"), "Coverage".into()).unwrap();
            Store.Register(&Snapshot, Base).unwrap();
            Store
                .Save(
                    &Snapshot,
                    &[(Key, vec![P(1000, 1, true)])],
                    &[],
                    Base + 1000,
                )
                .unwrap();
            Store
                .Save(
                    &Snapshot,
                    &[(
                        Key,
                        vec![
                            P(6000, 2, true),
                            P(16000, 2, false),
                            P(21000, 2, true),
                            P(31000, 2, false),
                        ],
                    )],
                    &[],
                    Base + 31000,
                )
                .unwrap();
            let Id = Store.Lookup(Key).unwrap().unwrap();
            // The old recorder's unchanged eleven-column INSERT must still work.
            // Old incomplete rows cannot be retroactively classified as missing.
            Store
                .Exec(&format!(
                    "INSERT INTO Samples VALUES({Id},{},{},100,10,1,2,0,100,100,15000)",
                    Base + 45000,
                    Base + 46000
                ))
                .unwrap();
            let R = Store
                .Read(&HistoryRequest {
                    Serial: 1,
                    Key,
                    Path: "C:\\Test.exe".into(),
                    SeriesId: None,
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert_eq!(R.Points.len(), 4);
            assert!(R.Points[0].Complete);
            assert_eq!(R.Flags[0], BUCKET_MEMBERSHIP);
            assert!(R.Points[1].Complete);
            assert_eq!(R.Flags[1], BUCKET_INCOMPLETE);
            assert!(!R.Points[2].Complete);
            assert_eq!(R.Flags[2], BUCKET_INCOMPLETE);
            assert!(!R.Points[3].Complete);
            assert_eq!(R.Flags[3], LEGACY_INCOMPLETE);
            Store.Maintain(Base + 3_600_000 + 60_000).unwrap();
            let R = Store
                .Read(&HistoryRequest {
                    Serial: 2,
                    Key,
                    Path: "C:\\Test.exe".into(),
                    SeriesId: None,
                    SinceUnixMs: 0,
                })
                .unwrap();
            assert_eq!(R.Points.len(), 1);
            assert_eq!(
                R.Flags[0],
                BUCKET_MEMBERSHIP | BUCKET_INCOMPLETE | LEGACY_INCOMPLETE
            );
        }
        let Resolved = Directory.canonicalize().unwrap();
        assert!(Resolved.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        std::fs::remove_dir_all(Resolved).unwrap();
    }
}
