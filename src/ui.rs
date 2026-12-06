mod capture;
mod graph;
mod inspector;
mod theme;
mod tray;

use crate::collector::{Collector, DATA_READY, SharedState, UnixMs};
use crate::events::ObservationEvent;
use crate::history::{Sample, SeriesKey, Trend};
use crate::metadata::{ImageDetails, ProcessDetails};
use crate::model::{CsvText, FormatBytes, ProcessIdentity, Snapshot};
use crate::storage::{HistoricalSeries, HistoryRequest};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use theme::{Fill, Palette, Rounded, Text, ThemeMode};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const SEARCH: i32 = 101;
const WATCH: i32 = 103;
const EXPORT: i32 = 104;
const LIST: i32 = 105;
const CHART: i32 = 106;
const INSPECT: i32 = 107;
const PIN: i32 = 108;
const THEME: i32 = 109;
const COMMIT: i32 = 110;
const RAM: i32 = 111;
const SESSIONS: i32 = 112;
const RESET: i32 = 113;
const TAB_BASE: i32 = 200;
const RANGE_BASE: i32 = 220;
const UPDATE: i32 = 114;
const PREFERENCES: i32 = 115;
const TRAY_RESET: i32 = 116;
const COMMAND: u32 = WM_APP + 20;
const SELECT: u32 = WM_APP + 21;
const LAYOUT: u32 = WM_APP + 22;
const SMOKE_CAPTURE: u32 = WM_APP + 23;
const GRAPH_CHANGED: u32 = WM_APP + 24;
const SMOKE_RESIZE: u32 = WM_APP + 25;
const SMOKE_LIFECYCLE: u32 = WM_APP + 26;
const TAB_NAMES: [&str; 7] = [
    "Applications",
    "Processes",
    "Timeline",
    "Startup",
    "Findings",
    "History",
    "Diagnostics",
];
const RANGES: [u64; 5] = [300_000, 1_800_000, 3_600_000, 86_400_000, 7 * 86_400_000];

fn Wide(Text: &str) -> Vec<u16> {
    Text.encode_utf16().chain(Some(0)).collect()
}
pub fn DataDirectory() -> std::path::PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("TaskLensMonitor")
}
pub fn Log(Message: &str) {
    let Directory = DataDirectory();
    if std::fs::create_dir_all(&Directory).is_err() {
        return;
    }
    let Path = Directory.join("Diagnostics.log");
    if std::fs::metadata(&Path).is_ok_and(|M| M.len() > 1024 * 1024) {
        let _ = std::fs::remove_file(Directory.join("Diagnostics.previous.log"));
        let _ = std::fs::rename(&Path, Directory.join("Diagnostics.previous.log"));
    }
    if let Ok(mut File) = OpenOptions::new().create(true).append(true).open(Path) {
        let _ = writeln!(File, "{} {Message}", UnixMs());
    }
}
pub(super) fn Timestamp(Unix: u64) -> String {
    unsafe {
        let Value = Unix
            .saturating_mul(10_000)
            .saturating_add(116_444_736_000_000_000);
        let File = FILETIME {
            dwLowDateTime: Value as u32,
            dwHighDateTime: (Value >> 32) as u32,
        };
        let mut Time: SYSTEMTIME = zeroed();
        if windows_sys::Win32::System::Time::FileTimeToSystemTime(&File, &mut Time) == 0 {
            return "Unknown time".into();
        }
        format!(
            "{:02}/{:02} {:02}:{:02}:{:02} UTC",
            Time.wMonth, Time.wDay, Time.wHour, Time.wMinute, Time.wSecond
        )
    }
}
fn Signed(Value: Option<i128>) -> String {
    Value
        .map(|V| {
            format!(
                "{}{}",
                if V >= 0 { "+" } else { "−" },
                FormatBytes(V.unsigned_abs().min(u64::MAX as u128) as u64)
            )
        })
        .unwrap_or_else(|| "Unavailable".into())
}
fn Memory(Value: Option<u64>, Complete: bool) -> String {
    Value
        .map(|V| format!("{}{}", if Complete { "" } else { "≥ " }, FormatBytes(V)))
        .unwrap_or_else(|| "Unavailable".into())
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Selection {
    Series(SeriesKey),
    Event(u64, String, String),
    Startup(String),
    Historical(i64),
}
#[derive(Clone)]
struct ViewRow {
    Cells: [String; 5],
    Selection: Selection,
    Values: [f64; 4],
    Depth: u16,
    Expandable: bool,
    Icon: i32,
    Event: Option<ObservationEvent>,
}
#[derive(Clone, Copy, Default)]
struct Geometry {
    Width: i32,
    Height: i32,
    Split: i32,
    DetailTop: i32,
    GraphTop: i32,
    GraphHeight: i32,
}

struct WindowContext {
    Ui: RefCell<UiState>,
    Projection: RefCell<Arc<Vec<ViewRow>>>,
    PendingSelection: RefCell<Option<Selection>>,
    Palette: Cell<Palette>,
    BackgroundBrush: Cell<HBRUSH>,
    SurfaceBrush: Cell<HBRUSH>,
    Updating: Cell<bool>,
    ActiveTab: Cell<usize>,
    ActiveRange: Cell<usize>,
    Font: Cell<HFONT>,
    Bold: Cell<HFONT>,
    Large: Cell<HFONT>,
    List: Cell<HWND>,
    SelectedIndex: Cell<i32>,
    Geometry: Cell<Geometry>,
    Plot: RefCell<graph::Plot>,
    TaskbarCreated: Cell<u32>,
}
impl WindowContext {
    fn New(Smoke: bool) -> Self {
        let Palette = Palette::Resolve(ThemeMode::System);
        Self {
            Ui: RefCell::new(UiState::New(Smoke)),
            Projection: RefCell::new(Arc::new(Vec::new())),
            PendingSelection: RefCell::new(None),
            Palette: Cell::new(Palette),
            BackgroundBrush: Cell::new(null_mut()),
            SurfaceBrush: Cell::new(null_mut()),
            Updating: Cell::new(false),
            ActiveTab: Cell::new(0),
            ActiveRange: Cell::new(1),
            Font: Cell::new(null_mut()),
            Bold: Cell::new(null_mut()),
            Large: Cell::new(null_mut()),
            List: Cell::new(null_mut()),
            SelectedIndex: Cell::new(-1),
            Geometry: Cell::new(Geometry::default()),
            Plot: RefCell::new(graph::Plot::default()),
            TaskbarCreated: Cell::new(0),
        }
    }
}
struct UiState {
    Window: HWND,
    Search: HWND,
    List: HWND,
    Chart: HWND,
    Watch: HWND,
    Pin: HWND,
    Inspect: HWND,
    Export: HWND,
    Theme: HWND,
    Tabs: Vec<HWND>,
    RangeButtons: Vec<HWND>,
    MetricButtons: Vec<HWND>,
    Sessions: HWND,
    Inspector: HWND,
    Settings: HWND,
    Update: HWND,
    SetupWindow: HWND,
    Preferences: crate::lifecycle::Preferences,
    TrayAvailable: bool,
    Updater: Option<crate::updates::Client>,
    Collector: Option<Collector>,
    Shared: Arc<Mutex<SharedState>>,
    Snapshot: Arc<Snapshot>,
    Mode: usize,
    Sort: usize,
    Descending: bool,
    Expanded: HashSet<ProcessIdentity>,
    Selected: Option<Selection>,
    SelectedKey: Option<SeriesKey>,
    SelectedName: String,
    SelectedPath: String,
    SelectedSeries: Option<i64>,
    Rows: Vec<ViewRow>,
    Points: Vec<Sample>,
    Events: Vec<ObservationEvent>,
    Images: HashMap<String, ImageDetails>,
    Details: Option<ProcessDetails>,
    Trends: HashMap<SeriesKey, Trend>,
    Watched: HashSet<SeriesKey>,
    Pins: HashSet<String>,
    Icons: HIMAGELIST,
    IconIndices: HashMap<String, i32>,
    ThemeMode: ThemeMode,
    Revision: u64,
    RequestSerial: u64,
    RequestPending: bool,
    HistorySerial: u64,
    LastHistoryRequest: Instant,
    HistoryOptions: Vec<HistoricalSeries>,
    LastFilter: String,
    Status: String,
    Evidence: String,
    StartupStatus: String,
    HistoryStatus: String,
    HistoryBytes: usize,
    HistoryPoints: usize,
    CollectionMs: u64,
    UiMs: u64,
    Ratio: f64,
    Dragging: bool,
    Smoke: bool,
    Started: Instant,
    SmokeDuration: u64,
    SmokeChecks: bool,
    SmokePassed: bool,
    SmokeWatched: bool,
    SmokeThemePassed: bool,
    SmokeLifecyclePassed: bool,
}
impl UiState {
    fn New(Smoke: bool) -> Self {
        Self {
            Window: null_mut(),
            Search: null_mut(),
            List: null_mut(),
            Chart: null_mut(),
            Watch: null_mut(),
            Pin: null_mut(),
            Inspect: null_mut(),
            Export: null_mut(),
            Theme: null_mut(),
            Tabs: Vec::new(),
            RangeButtons: Vec::new(),
            MetricButtons: Vec::new(),
            Sessions: null_mut(),
            Inspector: null_mut(),
            Settings: null_mut(),
            Update: null_mut(),
            SetupWindow: null_mut(),
            Preferences: if Smoke {
                Default::default()
            } else {
                crate::lifecycle::Preferences::Load()
            },
            TrayAvailable: false,
            Updater: None,
            Collector: None,
            Shared: Arc::new(Mutex::new(SharedState::default())),
            Snapshot: Arc::new(Snapshot::default()),
            Mode: 0,
            Sort: 1,
            Descending: true,
            Expanded: HashSet::new(),
            Selected: None,
            SelectedKey: None,
            SelectedName: String::new(),
            SelectedPath: String::new(),
            SelectedSeries: None,
            Rows: Vec::new(),
            Points: Vec::new(),
            Events: Vec::new(),
            Images: HashMap::new(),
            Details: None,
            Trends: HashMap::new(),
            Watched: HashSet::new(),
            Pins: HashSet::new(),
            Icons: 0,
            IconIndices: HashMap::new(),
            ThemeMode: if Smoke {
                ThemeMode::Dark
            } else {
                ThemeMode::System
            },
            Revision: u64::MAX,
            RequestSerial: 0,
            RequestPending: false,
            HistorySerial: 0,
            LastHistoryRequest: Instant::now(),
            HistoryOptions: Vec::new(),
            LastFilter: String::new(),
            Status: String::new(),
            Evidence: String::new(),
            StartupStatus: String::new(),
            HistoryStatus: String::new(),
            HistoryBytes: 0,
            HistoryPoints: 0,
            CollectionMs: 0,
            UiMs: 0,
            Ratio: 0.42,
            Dragging: false,
            Smoke,
            Started: Instant::now(),
            SmokeDuration: std::env::args()
                .skip_while(|A| A != "--smoke-seconds")
                .nth(1)
                .and_then(|A| A.parse().ok())
                .unwrap_or(15)
                .clamp(12, 300),
            SmokeChecks: false,
            SmokePassed: false,
            SmokeWatched: false,
            SmokeThemePassed: false,
            SmokeLifecyclePassed: false,
        }
    }
    fn S(&self, Value: i32) -> i32 {
        (Value as i64 * unsafe { GetDpiForWindow(self.Window) }.max(96) as i64 / 96) as i32
    }
    fn Wake(&self) {
        if let Some(C) = &self.Collector {
            C.Wake();
        }
    }
    fn Control(&self, Class: &str, Text: &str, Style: u32, Id: i32) -> Result<HWND, String> {
        let Window = unsafe {
            CreateWindowExW(
                0,
                Wide(Class).as_ptr(),
                Wide(Text).as_ptr(),
                WS_CHILD | WS_VISIBLE | Style,
                0,
                0,
                0,
                0,
                self.Window,
                Id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            )
        };
        if Window.is_null() {
            Err(format!("Native control creation failed: {Class}"))
        } else {
            Ok(Window)
        }
    }
    fn Button(&self, Text: &str, Id: i32) -> Result<HWND, String> {
        self.Control("BUTTON", Text, WS_TABSTOP | BS_OWNERDRAW as u32, Id)
    }
    fn Create(&mut self, Context: &WindowContext) -> Result<(), String> {
        unsafe {
            let Common = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            if InitCommonControlsEx(&Common) == 0 {
                return Err("Common controls unavailable".into());
            }
            self.Search = self.Control("EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, SEARCH)?;
            SendMessageW(
                self.Search,
                EM_SETCUEBANNER,
                0,
                Wide("Search applications, paths or PIDs…").as_ptr() as isize,
            );
            for (Index, Name) in TAB_NAMES.iter().enumerate() {
                self.Tabs.push(self.Button(Name, TAB_BASE + Index as i32)?);
            }
            self.Theme = self.Button("Theme", THEME)?;
            self.Settings = self.Button("Settings", PREFERENCES)?;
            self.Update = self.Button("Update", UPDATE)?;
            ShowWindow(self.Update, SW_HIDE);
            self.Watch = self.Button("Watch", WATCH)?;
            self.Pin = self.Button("Pin", PIN)?;
            self.Inspect = self.Button("Inspect", INSPECT)?;
            self.Export = self.Button("Export", EXPORT)?;
            self.List = self.Control(
                "SysListView32",
                "",
                WS_TABSTOP
                    | LVS_REPORT
                    | LVS_OWNERDATA
                    | LVS_SHOWSELALWAYS
                    | LVS_SHAREIMAGELISTS
                    | LVS_SINGLESEL,
                LIST,
            )?;
            Context.List.set(self.List);
            SetWindowTheme(self.List, Wide("").as_ptr(), Wide("").as_ptr());
            SendMessageW(
                self.List,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as isize,
            );
            self.Icons = ImageList_Create(24, 24, ILC_COLOR32, 128, 0);
            SendMessageW(
                self.List,
                LVM_SETIMAGELIST,
                LVSIL_SMALL as usize,
                self.Icons as isize,
            );
            self.Chart = self.Control(
                "TaskLensMemoryChart",
                "Memory timeline; wheel to zoom, drag to select, middle-drag to pan",
                WS_TABSTOP,
                CHART,
            )?;
            self.MetricButtons
                .push(self.Button("● Private commit", COMMIT)?);
            self.MetricButtons.push(self.Button("● Private RAM", RAM)?);
            for (Index, Name) in ["5m", "30m", "1h", "24h", "7d"].iter().enumerate() {
                self.RangeButtons
                    .push(self.Button(Name, RANGE_BASE + Index as i32)?);
            }
            self.RangeButtons.push(self.Button("Live", RESET)?);
            self.Sessions = self.Button("Live recording ▾", SESSIONS)?;
            self.UpdateSessions();
            self.SetFonts(Context);
            self.ApplyTheme(Context);
            self.Columns();
            self.Layout(Context);
            let Header = SendMessageW(self.List, LVM_GETHEADER, 0, 0) as HWND;
            SetWindowSubclass(
                Header,
                Some(HeaderProc),
                1,
                Context as *const WindowContext as usize,
            );
            Ok(())
        }
    }
    fn SetFonts(&self, Context: &WindowContext) {
        unsafe {
            for (Slot, Size, Weight) in [
                (&Context.Font, 13, 400),
                (&Context.Bold, 14, 600),
                (&Context.Large, 22, 600),
            ] {
                let Font = CreateFontW(
                    -self.S(Size),
                    0,
                    0,
                    0,
                    Weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    0,
                    Wide("Segoe UI").as_ptr(),
                );
                let Old = Slot.replace(Font);
                if !Old.is_null() {
                    DeleteObject(Old);
                }
            }
            for Child in self
                .Tabs
                .iter()
                .chain(self.RangeButtons.iter())
                .chain(self.MetricButtons.iter())
                .copied()
                .chain([
                    self.Search,
                    self.List,
                    self.Watch,
                    self.Pin,
                    self.Inspect,
                    self.Export,
                    self.Theme,
                    self.Sessions,
                    self.Settings,
                    self.Update,
                ])
            {
                SendMessageW(Child, WM_SETFONT, Context.Font.get() as usize, 1);
            }
        }
    }
    fn ApplyTheme(&self, Context: &WindowContext) {
        unsafe {
            let P = Palette::Resolve(self.ThemeMode);
            Context.Palette.set(P);
            for (Slot, Color) in [
                (&Context.BackgroundBrush, P.Background),
                (&Context.SurfaceBrush, P.Surface),
            ] {
                let New = CreateSolidBrush(Color);
                let Old = Slot.replace(New);
                if !Old.is_null() {
                    DeleteObject(Old);
                }
            }
            for Attribute in [DWMWA_CAPTION_COLOR, DWMWA_BORDER_COLOR] {
                DwmSetWindowAttribute(
                    self.Window,
                    Attribute as u32,
                    (&P.Background as *const u32).cast(),
                    4,
                );
            }
            DwmSetWindowAttribute(
                self.Window,
                DWMWA_TEXT_COLOR as u32,
                (&P.Text as *const u32).cast(),
                4,
            );
            let Dark = P.Dark as i32;
            DwmSetWindowAttribute(
                self.Window,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&Dark as *const i32).cast(),
                4,
            );
            SendMessageW(self.List, LVM_SETBKCOLOR, 0, P.Background as isize);
            SendMessageW(self.List, LVM_SETTEXTBKCOLOR, 0, P.Background as isize);
            SendMessageW(self.List, LVM_SETTEXTCOLOR, 0, P.Text as isize);
            // WS_CLIPCHILDREN keeps parent invalidation out of child controls. Mark
            // the entire hierarchy dirty; a click must not be required to repaint.
            // Leave painting queued: synchronous painting here would reenter Ui
            // while the theme command still holds its mutable controller borrow.
            theme::Invalidate(self.Window);
            inspector::ApplyTheme(self.Inspector, Context);
        }
    }
    fn Columns(&self) {
        unsafe {
            while SendMessageW(self.List, LVM_DELETECOLUMN, 0, 0) != 0 {}
            let Names = match self.Mode {
                0 | 1 => [
                    "Application / process",
                    "Commit",
                    "RAM",
                    "Change / min",
                    "Processes / PID",
                ],
                2 => ["Observation", "Application", "Evidence", "Time", ""],
                3 => [
                    "Startup entry",
                    "Source",
                    "Target / shortcut",
                    "Observed",
                    "",
                ],
                4 => [
                    "Finding",
                    "Application",
                    "Supporting observation",
                    "Time",
                    "",
                ],
                6 => ["Monitor metric", "Value", "Measurement context", "", ""],
                _ => [
                    "Historical session",
                    "Type",
                    "Executable",
                    "First observed",
                    "PID",
                ],
            };
            let Widths = match self.Mode {
                0 | 1 => [290, 125, 120, 140, 115],
                2 | 4 => [230, 170, 400, 145, 0],
                3 => [200, 270, 380, 130, 0],
                _ => [200, 100, 400, 150, 80],
            };
            for (Index, Name) in Names.iter().enumerate() {
                let mut Text = Wide(Name);
                let mut Column: LVCOLUMNW = zeroed();
                Column.mask = LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM;
                Column.cx = self.S(Widths[Index]);
                Column.pszText = Text.as_mut_ptr();
                Column.iSubItem = Index as i32;
                SendMessageW(
                    self.List,
                    LVM_INSERTCOLUMNW,
                    Index,
                    (&Column as *const LVCOLUMNW) as isize,
                );
            }
        }
    }
    fn Layout(&self, Context: &WindowContext) {
        unsafe {
            let mut R: RECT = zeroed();
            GetClientRect(self.Window, &mut R);
            let M = self.S(16);
            let W = R.right - 2 * M;
            let Top = self.S(145);
            let Bottom = R.bottom - self.S(28);
            let Available = (Bottom - Top).max(self.S(430));
            let ListHeight = ((Available - self.S(340)) as f64 * self.Ratio / 0.42) as i32;
            let ListHeight =
                ListHeight.clamp(self.S(100), (Available - self.S(300)).max(self.S(100)));
            let Detail = Top + ListHeight + self.S(15);
            let GraphTop = Detail + self.S(125);
            let GraphHeight = (Bottom - GraphTop - self.S(62)).max(self.S(95));
            Context.Geometry.set(Geometry {
                Width: R.right,
                Height: R.bottom,
                Split: Top + ListHeight,
                DetailTop: Detail,
                GraphTop,
                GraphHeight,
            });
            let TabWidth = ((W - self.S(162)) / 7).min(self.S(115));
            for (Index, Tab) in self.Tabs.iter().enumerate() {
                MoveWindow(
                    *Tab,
                    M + Index as i32 * TabWidth,
                    self.S(88),
                    TabWidth - self.S(3),
                    self.S(28),
                    1,
                );
            }
            MoveWindow(
                self.Theme,
                R.right - M - self.S(74),
                self.S(88),
                self.S(74),
                self.S(28),
                1,
            );
            MoveWindow(
                self.Settings,
                R.right - M - self.S(154),
                self.S(88),
                self.S(74),
                self.S(28),
                1,
            );
            MoveWindow(
                self.Update,
                R.right - M - self.S(114),
                self.S(16),
                self.S(100),
                self.S(25),
                1,
            );
            MoveWindow(
                self.Search,
                M + self.S(10),
                self.S(119),
                W - self.S(20),
                self.S(24),
                1,
            );
            MoveWindow(self.List, M, Top, W, ListHeight, 1);
            let ButtonWidth = self.S(70);
            for (Index, Button) in [self.Watch, self.Pin, self.Inspect, self.Export]
                .iter()
                .enumerate()
            {
                MoveWindow(
                    *Button,
                    R.right - M - self.S(12) - ButtonWidth * (4 - Index as i32),
                    Detail + self.S(9),
                    ButtonWidth - self.S(4),
                    self.S(25),
                    1,
                );
            }
            let ControlsY = Detail + self.S(94);
            let MetricWidth = self.S(118);
            for (Index, Button) in self.MetricButtons.iter().enumerate() {
                MoveWindow(
                    *Button,
                    M + self.S(10) + Index as i32 * MetricWidth,
                    ControlsY,
                    MetricWidth - self.S(4),
                    self.S(25),
                    1,
                );
            }
            let RangeStart = M + self.S(10) + 2 * MetricWidth;
            for (Index, Button) in self.RangeButtons.iter().enumerate() {
                MoveWindow(
                    *Button,
                    RangeStart + Index as i32 * self.S(43),
                    ControlsY,
                    self.S(40),
                    self.S(25),
                    1,
                );
            }
            let SessionWidth = (W - (RangeStart - M) - 6 * self.S(43) - self.S(20)).max(self.S(90));
            MoveWindow(
                self.Sessions,
                R.right - M - SessionWidth - self.S(10),
                ControlsY,
                SessionWidth,
                self.S(25),
                1,
            );
            MoveWindow(
                self.Chart,
                M + self.S(8),
                GraphTop,
                W - self.S(16),
                GraphHeight,
                1,
            );
            InvalidateRect(self.Window, null(), 0);
            InvalidateRect(self.Chart, null(), 0);
        }
    }
    fn Filter(&self) -> String {
        unsafe {
            let mut Text =
                vec![0u16; GetWindowTextLengthW(self.Search).clamp(0, 4096) as usize + 1];
            let N =
                GetWindowTextW(self.Search, Text.as_mut_ptr(), Text.len() as i32).max(0) as usize;
            String::from_utf16_lossy(&Text[..N]).to_lowercase()
        }
    }
    fn Friendly(&self, Name: &str, Path: &str) -> String {
        self.Images
            .get(&Path.to_lowercase())
            .filter(|I| !I.FriendlyName.is_empty())
            .map(|I| I.FriendlyName.clone())
            .unwrap_or_else(|| Name.strip_suffix(".exe").unwrap_or(Name).to_string())
    }
    fn ImageIndex(&self, Path: &str) -> i32 {
        *self.IconIndices.get(&Path.to_lowercase()).unwrap_or(&-1)
    }
    fn ProcessRow(&self, P: &crate::model::ProcessRecord, Depth: u16) -> ViewRow {
        let Key = SeriesKey {
            Identity: P.Identity,
            IsApplication: false,
        };
        let Trend = self.Trends.get(&Key).cloned().unwrap_or_default();
        let Name = if Depth > 0 {
            P.Name.to_string()
        } else {
            self.Friendly(&P.Name, P.Path.as_deref().unwrap_or(""))
        };
        ViewRow {
            Cells: [
                Name,
                Memory(P.Memory.map(|M| M.PrivateBytes), true),
                Memory(P.Memory.and_then(|M| M.PrivateResidentBytes), true),
                Rate(&Trend),
                P.Identity.Pid.to_string(),
            ],
            Selection: Selection::Series(Key),
            Values: [
                P.Memory.map_or(-1.0, |M| M.PrivateBytes as f64),
                P.Memory
                    .and_then(|M| M.PrivateResidentBytes)
                    .map_or(-1.0, |M| M as f64),
                Trend.BytesPerMinute.unwrap_or(f64::NEG_INFINITY),
                P.Identity.Pid as f64,
            ],
            Depth,
            Expandable: false,
            Icon: self.ImageIndex(P.Path.as_deref().unwrap_or("")),
            Event: None,
        }
    }
    fn RequestHistory(&mut self, Context: &WindowContext) {
        let Some(Key) = self.SelectedKey else {
            return;
        };
        self.RequestSerial += 1;
        self.RequestPending = true;
        self.LastHistoryRequest = Instant::now();
        let Range = Context.Plot.borrow().RangeMs;
        let mut Shared = self.Shared.lock().unwrap_or_else(|E| E.into_inner());
        let End = Context.Plot.borrow().End.unwrap_or_else(UnixMs);
        Shared.HistoryRequest = Some(HistoryRequest {
            Serial: self.RequestSerial,
            Key,
            Path: self.SelectedPath.clone(),
            SeriesId: self.SelectedSeries,
            SinceUnixMs: if self.SelectedSeries.is_some() {
                0
            } else {
                End.saturating_sub(Range.max(3_600_000))
            },
        });
        drop(Shared);
        self.Wake();
    }
    fn Select(&mut self, Selection: Selection, Context: &WindowContext) {
        if self.Selected.as_ref() != Some(&Selection) {
            Context.Plot.borrow_mut().End = None;
            self.HistorySerial = 0;
        }
        self.Selected = Some(Selection.clone());
        self.SelectedSeries = None;
        match &Selection {
            Selection::Series(Key) => self.SelectedKey = Some(*Key),
            Selection::Historical(Id) => {
                let Shared = self.Shared.lock().unwrap_or_else(|E| E.into_inner());
                if let Some(R) = Shared.StoredSeries.iter().find(|S| S.Id == *Id) {
                    self.SelectedKey = Some(SeriesKey {
                        Identity: ProcessIdentity {
                            Pid: R.Pid,
                            CreationTime: R.CreationTime,
                            Observation: 0,
                        },
                        IsApplication: R.IsApplication,
                    });
                    self.SelectedName = R.Name.clone();
                    self.SelectedPath = R.Path.clone();
                    self.SelectedSeries = Some(*Id);
                }
            }
            Selection::Event(_, _, _) => {
                self.SelectedKey = None;
                self.SelectedPath.clear();
                if let Some(E) = self
                    .Rows
                    .iter()
                    .find(|R| R.Selection == Selection)
                    .and_then(|R| R.Event.clone())
                {
                    self.Evidence = format!("{} · {}", E.Kind, E.Detail);
                    self.SelectedKey = E.Target;
                    self.SelectedName = E.Title;
                }
            }
            Selection::Startup(_) => {
                self.SelectedKey = None;
                self.SelectedPath.clear();
                if let Some(R) = self.Rows.iter().find(|R| R.Selection == Selection) {
                    self.SelectedName = R.Cells[0].clone();
                    self.Evidence = R
                        .Cells
                        .iter()
                        .filter(|S| !S.is_empty())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" · ");
                }
            }
        }
        if let Some(Key) = self.SelectedKey {
            if Key.IsApplication {
                if let Some(App) = self
                    .Snapshot
                    .Applications
                    .iter()
                    .find(|A| A.Identity == Key.Identity)
                {
                    self.SelectedName = self.Friendly(&App.Name, App.Path.as_deref().unwrap_or(""));
                    self.SelectedPath = App.Path.as_deref().unwrap_or("").to_string();
                }
            } else if let Some(P) = self
                .Snapshot
                .Processes
                .iter()
                .find(|P| P.Identity == Key.Identity)
            {
                self.SelectedName = self.Friendly(&P.Name, P.Path.as_deref().unwrap_or(""));
                self.SelectedPath = P.Path.as_deref().unwrap_or("").to_string();
            }
            self.Shared
                .lock()
                .unwrap_or_else(|E| E.into_inner())
                .InspectRequest = Some((Key.Identity, self.SelectedPath.clone()));
            self.Wake();
            self.RequestHistory(Context);
        }
        self.Refresh(Context, true);
    }
    fn Refresh(&mut self, Context: &WindowContext, Force: bool) {
        let Started = Instant::now();
        let Filter = self.Filter();
        let (
            Snapshot,
            Trends,
            Events,
            Startups,
            Historical,
            Watched,
            Pins,
            Images,
            Details,
            Revision,
            History,
            Raw,
        ) = {
            let Shared = self.Shared.lock().unwrap_or_else(|E| E.into_inner());
            if !Force && Shared.Revision == self.Revision && Filter == self.LastFilter {
                return;
            }
            self.HistoryBytes = Shared.History.AllocatedBytes();
            self.HistoryPoints = Shared.History.PointCount;
            self.Status = if !Shared.WorkerStatus.is_empty() {
                Shared.WorkerStatus.clone()
            } else {
                String::new()
            };
            self.StartupStatus = Shared.StartupStatus.clone();
            self.HistoryStatus = Shared.HistoryStatus.clone();
            (
                Arc::clone(&Shared.Snapshot),
                Shared.History.Trends.clone(),
                Shared.Events.Items.iter().cloned().collect::<Vec<_>>(),
                Shared.StartupEntries.clone(),
                Shared.StoredSeries.clone(),
                Shared.Watched.clone(),
                Shared.PinnedPaths.clone(),
                Shared.Images.clone(),
                Shared.Details.clone(),
                Shared.Revision,
                Shared.HistoryResult.clone(),
                self.SelectedKey
                    .map(|K| Shared.History.Points(K))
                    .unwrap_or_default(),
            )
        };
        self.Snapshot = Snapshot;
        self.Trends = Trends;
        self.Events = Events;
        self.Images = Images;
        self.Details = Details;
        self.Watched = Watched;
        self.Pins = Pins;
        self.Revision = Revision;
        self.CollectionMs = self.Snapshot.CollectionMs;
        self.LastFilter = Filter.clone();
        self.AddImages();
        let mut Roots = Vec::new();
        self.Rows.clear();
        match self.Mode {
            0 => {
                for App in &self.Snapshot.Applications {
                    if !Filter.is_empty()
                        && !self
                            .Snapshot
                            .Processes
                            .iter()
                            .any(|P| P.Application == App.Identity && Matches(P, &Filter))
                    {
                        continue;
                    }
                    let Key = SeriesKey {
                        Identity: App.Identity,
                        IsApplication: true,
                    };
                    let T = self.Trends.get(&Key).cloned().unwrap_or_default();
                    let Path = App.Path.as_deref().unwrap_or("");
                    Roots.push(ViewRow {
                        Cells: [
                            format!(
                                "{}{}",
                                if App.Members.len() > 1 {
                                    if self.Expanded.contains(&App.Identity) {
                                        "▾ "
                                    } else {
                                        "▸ "
                                    }
                                } else {
                                    ""
                                },
                                self.Friendly(&App.Name, Path)
                            ),
                            Memory(App.PrivateBytes, App.IsComplete() && self.Snapshot.Complete),
                            Memory(
                                App.PrivateResidentBytes,
                                App.KnownResidentCount == App.Members.len()
                                    && self.Snapshot.Complete,
                            ),
                            Rate(&T),
                            App.Members.len().to_string(),
                        ],
                        Selection: Selection::Series(Key),
                        Values: [
                            App.PrivateBytes.map_or(-1.0, |V| V as f64),
                            App.PrivateResidentBytes.map_or(-1.0, |V| V as f64),
                            T.BytesPerMinute.unwrap_or(f64::NEG_INFINITY),
                            App.Members.len() as f64,
                        ],
                        Depth: 0,
                        Expandable: App.Members.len() > 1,
                        Icon: self.ImageIndex(Path),
                        Event: None,
                    });
                }
                self.SortRows(&mut Roots);
                for Root in Roots {
                    let Key = match Root.Selection {
                        Selection::Series(K) => K,
                        _ => continue,
                    };
                    self.Rows.push(Root);
                    if self.Expanded.contains(&Key.Identity) || !Filter.is_empty() {
                        let mut Members: Vec<_> = self
                            .Snapshot
                            .Processes
                            .iter()
                            .filter(|P| P.Application == Key.Identity)
                            .collect();
                        Members.sort_by_key(|P| {
                            (P.Parent != Some(Key.Identity), P.Parent, P.Identity)
                        });
                        for P in Members {
                            let mut Depth = 1u16;
                            let mut Parent = P.Parent;
                            for _ in 0..12 {
                                if let Some(Id) = Parent.filter(|Id| *Id != Key.Identity) {
                                    if let Some(P) =
                                        self.Snapshot.Processes.iter().find(|P| P.Identity == Id)
                                    {
                                        Depth += 1;
                                        Parent = P.Parent;
                                    } else {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                            self.Rows.push(self.ProcessRow(P, Depth));
                        }
                    }
                }
            }
            1 => {
                let mut Rows = self
                    .Snapshot
                    .Processes
                    .iter()
                    .filter(|P| Matches(P, &Filter))
                    .map(|P| self.ProcessRow(P, 0))
                    .collect();
                self.SortRows(&mut Rows);
                self.Rows = Rows;
            }
            2 | 4 => {
                for E in &self.Events {
                    if self.Mode == 4 && !E.Finding {
                        continue;
                    }
                    if self.Mode == 2 && self.SelectedKey.is_some_and(|K| !E.Matches(K)) {
                        continue;
                    }
                    if !format!("{} {} {}", E.Kind, E.Title, E.Detail)
                        .to_lowercase()
                        .contains(&Filter)
                    {
                        continue;
                    }
                    self.Rows.push(ViewRow {
                        Cells: [
                            E.Kind.clone(),
                            E.Title.clone(),
                            E.Detail.clone(),
                            Timestamp(E.UnixMs),
                            String::new(),
                        ],
                        Selection: Selection::Event(E.UnixMs, E.Kind.clone(), E.Title.clone()),
                        Values: [0.0; 4],
                        Depth: 0,
                        Expandable: false,
                        Icon: -1,
                        Event: Some(E.clone()),
                    });
                }
            }
            3 => {
                for E in &Startups {
                    if !format!("{} {} {}", E.Name, E.Source, E.Target)
                        .to_lowercase()
                        .contains(&Filter)
                    {
                        continue;
                    }
                    self.Rows.push(ViewRow {
                        Cells: [
                            E.Name.clone(),
                            E.Source.clone(),
                            E.Target.clone(),
                            "Observed this recording".into(),
                            String::new(),
                        ],
                        Selection: Selection::Startup(E.Key()),
                        Values: [0.0; 4],
                        Depth: 0,
                        Expandable: false,
                        Icon: -1,
                        Event: None,
                    });
                }
            }
            6 => {
                let D = self
                    .Shared
                    .lock()
                    .unwrap_or_else(|E| E.into_inner())
                    .Diagnostics
                    .clone();
                let Metrics = [
                    (
                        "Sampled peak private commit",
                        FormatBytes(D.PrivateCommitPeak),
                        "Monitor only; sampled every full discovery pass",
                    ),
                    (
                        "Sampled peak private RAM",
                        FormatBytes(D.PrivateResidentPeak),
                        "Private resident working set; monitor only",
                    ),
                    (
                        "Average CPU",
                        format!("{:.3}%", D.CpuAverage),
                        "Percent of one logical CPU, since measurement baseline",
                    ),
                    (
                        "Peak interval CPU",
                        format!("{:.3}%", D.CpuIntervalPeak),
                        "Largest sampled interval, not instantaneous peak",
                    ),
                    (
                        "GDI / USER objects",
                        format!("{} / {}", D.GdiObjects, D.UserObjects),
                        "Windows resource counts for this process",
                    ),
                    (
                        "Process I/O writes",
                        FormatBytes(D.WriteBytes),
                        "All process file-write bytes since baseline; not physical disk bytes",
                    ),
                    (
                        "Peak scheduling delay",
                        format!("{} ms", D.SchedulingDelayPeakMs),
                        "Full discovery start after its nominal deadline",
                    ),
                    (
                        "Retired / dropped points",
                        D.DroppedPoints.to_string(),
                        "History budget or admission pressure",
                    ),
                    (
                        "History allocation estimate",
                        FormatBytes(self.HistoryBytes as u64),
                        "Deque capacities plus estimated map allocations",
                    ),
                    (
                        "Raw history points",
                        self.HistoryPoints.to_string(),
                        "Bounded to 120,000 points and 4,096 series",
                    ),
                    (
                        "Latest collection / UI",
                        format!("{} / {} ms", self.CollectionMs, self.UiMs),
                        "Last collection pass and UI projection",
                    ),
                    (
                        "Persistent history",
                        self.HistoryStatus.clone(),
                        "Local SQLite; no network synchronization",
                    ),
                ];
                for (Name, Value, Detail) in Metrics {
                    if !format!("{Name} {Value} {Detail}")
                        .to_lowercase()
                        .contains(&Filter)
                    {
                        continue;
                    }
                    self.Rows.push(ViewRow {
                        Cells: [
                            Name.into(),
                            Value,
                            Detail.into(),
                            String::new(),
                            String::new(),
                        ],
                        Selection: Selection::Startup(Name.into()),
                        Values: [0.0; 4],
                        Depth: 0,
                        Expandable: false,
                        Icon: -1,
                        Event: None,
                    });
                }
            }
            _ => {
                for S in Historical {
                    if !format!("{} {} {}", S.Name, S.Path, S.Pid)
                        .to_lowercase()
                        .contains(&Filter)
                    {
                        continue;
                    }
                    self.Rows.push(ViewRow {
                        Cells: [
                            S.Name.clone(),
                            if S.IsApplication {
                                "Application"
                            } else {
                                "Process"
                            }
                            .into(),
                            S.Path.clone(),
                            Timestamp(S.StartedUnixMs),
                            S.Pid.to_string(),
                        ],
                        Selection: Selection::Historical(S.Id),
                        Values: [0.0; 4],
                        Depth: 0,
                        Expandable: false,
                        Icon: self.ImageIndex(&S.Path),
                        Event: None,
                    });
                }
            }
        }
        if self.Selected.is_none()
            && let Some(Row) = self.Rows.first()
        {
            self.Selected = Some(Row.Selection.clone());
            if let Selection::Series(Key) = Row.Selection {
                self.SelectedKey = Some(Key);
            }
        }
        if let Some(Key) = self.SelectedKey {
            if let Some(A) = self
                .Snapshot
                .Applications
                .iter()
                .find(|A| Key.IsApplication && A.Identity == Key.Identity)
            {
                self.SelectedName = self.Friendly(&A.Name, A.Path.as_deref().unwrap_or(""));
                self.SelectedPath = A.Path.as_deref().unwrap_or("").to_string();
            } else if let Some(P) = self
                .Snapshot
                .Processes
                .iter()
                .find(|P| !Key.IsApplication && P.Identity == Key.Identity)
            {
                self.SelectedName = self.Friendly(&P.Name, P.Path.as_deref().unwrap_or(""));
                self.SelectedPath = P.Path.as_deref().unwrap_or("").to_string();
            }
        }
        if self.SelectedKey.is_some()
            && (self.RequestSerial == 0
                || self.SelectedSeries.is_none()
                    && !self.RequestPending
                    && self.LastHistoryRequest.elapsed().as_secs() >= 30)
        {
            self.RequestHistory(Context);
        }
        self.Points = Raw;
        let mut Plot = Context.Plot.borrow_mut();
        let Earliest = self.Points.first().map(|P| P.UnixMs);
        let UseHistory = self.SelectedKey.is_some()
            && self.RequestSerial > 0
            && (History.Serial == self.RequestSerial
                || self.HistorySerial != 0 && History.Serial == self.HistorySerial);
        let mut Data = Vec::new();
        if UseHistory {
            if History.Serial != self.HistorySerial {
                self.HistorySerial = History.Serial;
                self.RequestPending = false;
                self.HistoryOptions = History.Series.clone();
                self.UpdateSessions();
            }
            for (Index, P) in History.Points.iter().enumerate() {
                if self.SelectedSeries.is_none() && Earliest.is_some_and(|At| P.UnixMs >= At) {
                    continue;
                }
                let Range = History
                    .Ranges
                    .get(Index)
                    .copied()
                    .unwrap_or((P.PrivateBytes, P.PrivateBytes));
                Data.push(graph::Point {
                    Sample: *P,
                    Minimum: Range.0,
                    Maximum: Range.1,
                    GapMs: History.Resolutions.get(Index).copied().unwrap_or(15000) * 3,
                    Flags: History.Flags.get(Index).copied().unwrap_or(0),
                });
            }
        }
        if self.SelectedSeries.is_none() {
            for P in &self.Points {
                Data.push(graph::Point {
                    Sample: *P,
                    Minimum: P.PrivateBytes,
                    Maximum: P.PrivateBytes,
                    GapMs: 15000,
                    Flags: 0,
                });
            }
        }
        Data.sort_by_key(|P| P.Sample.UnixMs);
        Plot.Data = Data;
        Plot.Events = if self.SelectedSeries.is_some() && UseHistory {
            History.Events.clone()
        } else {
            self.Events
                .iter()
                .filter(|E| self.SelectedKey.is_some_and(|K| E.Matches(K)))
                .cloned()
                .collect()
        };
        drop(Plot);
        self.Evidence = if self.Mode == 3 || self.Mode == 6 {
            let Row = self
                .Rows
                .iter()
                .find(|R| Some(&R.Selection) == self.Selected.as_ref())
                .map(|R| {
                    R.Cells
                        .iter()
                        .filter(|S| !S.is_empty())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" · ")
                })
                .unwrap_or_default();
            format!(
                "{} {} {}",
                Row,
                if self.Mode == 3 {
                    self.StartupStatus.as_str()
                } else {
                    "Monitor diagnostics"
                },
                if self.Mode == 3 {
                    "Writer attribution is unavailable; existing entries form a baseline."
                } else {
                    "Peaks and CPU rates are sampled."
                }
            )
        } else {
            self.Rows.iter().find(|R|Some(&R.Selection)==self.Selected.as_ref()).and_then(|R|R.Event.as_ref()).map(|E|format!("{} · {}",E.Kind,E.Detail)).or_else(||self.Events.iter().find(|E|self.SelectedKey.is_some_and(|K|E.Matches(K))&&E.Finding).map(|E|format!("{} · {}",E.Kind,E.Detail))).unwrap_or_else(||"Coverage: protected or higher-integrity processes may be unreadable. Missing values are unavailable, never zero. Groups use validated ancestry and retained historical evidence.".into())
        };
        Context.SelectedIndex.set(
            self.Rows
                .iter()
                .position(|R| Some(&R.Selection) == self.Selected.as_ref())
                .map_or(-1, |I| I as i32),
        );
        *Context.Projection.borrow_mut() = Arc::new(self.Rows.clone());
        Context.Updating.set(true);
        unsafe {
            SendMessageW(
                self.List,
                LVM_SETITEMCOUNT,
                self.Rows.len(),
                LVSICF_NOSCROLL as isize,
            );
            let mut Item: LVITEMW = zeroed();
            Item.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
            SendMessageW(
                self.List,
                LVM_SETITEMSTATE,
                usize::MAX,
                (&Item as *const LVITEMW) as isize,
            );
            if let Some(I) = self
                .Rows
                .iter()
                .position(|R| Some(&R.Selection) == self.Selected.as_ref())
            {
                Item.state = LVIS_SELECTED | LVIS_FOCUSED;
                SendMessageW(
                    self.List,
                    LVM_SETITEMSTATE,
                    I,
                    (&Item as *const LVITEMW) as isize,
                );
            }
            InvalidateRect(self.List, null(), 0);
            InvalidateRect(self.Window, null(), 0);
            InvalidateRect(self.Chart, null(), 0);
            EnableWindow(
                self.Watch,
                self.SelectedKey.is_some_and(|K| {
                    K.Identity.IsStable()
                        && self.SelectedSeries.is_none()
                        && !self.Pins.contains(&self.SelectedPath.to_lowercase())
                }) as i32,
            );
            EnableWindow(
                self.Pin,
                (self.SelectedKey.is_some_and(|K| K.IsApplication)
                    && !self.SelectedPath.is_empty()
                    && self.SelectedSeries.is_none()) as i32,
            );
            SetWindowTextW(
                self.Watch,
                Wide(
                    if self.SelectedKey.is_some_and(|K| self.Watched.contains(&K)) {
                        "Unwatch"
                    } else {
                        "Watch"
                    },
                )
                .as_ptr(),
            );
            SetWindowTextW(
                self.Pin,
                Wide(if self.Pins.contains(&self.SelectedPath.to_lowercase()) {
                    "Unpin"
                } else {
                    "Pin"
                })
                .as_ptr(),
            );
            EnableWindow(self.Export, (!Context.Plot.borrow().Data.is_empty()) as i32);
        }
        Context.Updating.set(false);
        self.QueueImages();
        self.UiMs = Started.elapsed().as_millis() as u64;
        if !self.Inspector.is_null() {
            inspector::Update(self.Inspector, self);
        }
    }
    fn SortRows(&self, Rows: &mut Vec<ViewRow>) {
        let Column = self.Sort;
        Rows.sort_by(|A, B| {
            let O = if Column == 0 {
                A.Cells[0].to_lowercase().cmp(&B.Cells[0].to_lowercase())
            } else {
                A.Values[(Column - 1).min(3)].total_cmp(&B.Values[(Column - 1).min(3)])
            };
            if self.Descending { O.reverse() } else { O }
        });
    }
    fn QueueImages(&self) {
        let mut Shared = self.Shared.lock().unwrap_or_else(|E| E.into_inner());
        if Shared.Images.len() >= 128 {
            return;
        }
        for A in self.Snapshot.Applications.iter().take(24) {
            if let Some(P) = &A.Path {
                let P = P.to_lowercase();
                if !Shared.Images.contains_key(&P)
                    && !Shared.ImageQueue.contains(&P)
                    && Shared.ImageQueue.len() < 32
                {
                    Shared.ImageQueue.push_back(P);
                }
            }
        }
        let Wake = !Shared.ImageQueue.is_empty();
        drop(Shared);
        if Wake {
            self.Wake();
        }
    }
    fn AddImages(&mut self) {
        unsafe {
            for (P, I) in &self.Images {
                if self.IconIndices.contains_key(P)
                    || self.IconIndices.len() >= 128
                    || I.Pixels.len() != 2304
                {
                    continue;
                }
                let mut Info: BITMAPINFO = zeroed();
                Info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                Info.bmiHeader.biWidth = 24;
                Info.bmiHeader.biHeight = -24;
                Info.bmiHeader.biPlanes = 1;
                Info.bmiHeader.biBitCount = 32;
                let mut Pixels = null_mut();
                let Bitmap = CreateDIBSection(
                    null_mut(),
                    &Info,
                    DIB_RGB_COLORS,
                    &mut Pixels,
                    null_mut(),
                    0,
                );
                if !Bitmap.is_null() && !Pixels.is_null() {
                    std::ptr::copy_nonoverlapping(
                        I.Pixels.as_ptr(),
                        Pixels as *mut u8,
                        I.Pixels.len(),
                    );
                    let N = ImageList_Add(self.Icons, Bitmap, null_mut());
                    if N >= 0 {
                        self.IconIndices.insert(P.clone(), N);
                    }
                    DeleteObject(Bitmap);
                }
            }
        }
    }
    fn UpdateSessions(&self) {
        unsafe {
            let Label = self
                .SelectedSeries
                .and_then(|Id| self.HistoryOptions.iter().find(|S| S.Id == Id))
                .map(|S| format!("{} · PID {} ▾", Timestamp(S.StartedUnixMs), S.Pid))
                .unwrap_or_else(|| "Live recording ▾".into());
            SetWindowTextW(self.Sessions, Wide(&Label).as_ptr());
        }
    }
    fn Command(&mut self, Id: i32, Context: &WindowContext) {
        match Id {
            PREFERENCES | tray::PREFERENCES => {
                unsafe {
                    if !self.SetupWindow.is_null() && IsWindow(self.SetupWindow) != 0 {
                        ShowWindow(self.SetupWindow, SW_SHOWNORMAL);
                        return;
                    }
                }
                match crate::setup::Open(self.Window, crate::setup::Mode::Preferences) {
                    Ok(H) => self.SetupWindow = H,
                    Err(E) => self.Status = E,
                }
            }
            UPDATE => {
                if !self.Preferences.Updates {
                    return;
                }
                if let Some(U) = &self.Updater {
                    self.Status = match U.Download(unsafe { IsWindowVisible(self.Window) == 0 }) {
                        Ok(()) => "Downloading and verifying update…".into(),
                        Err(E) => E,
                    };
                    self.UpdateView();
                }
            }
            TRAY_RESET => {
                self.TrayAvailable = false;
                if self.Preferences.Background {
                    self.TrayAvailable = tray::Set(self.Window, true);
                }
            }
            V if (TAB_BASE..TAB_BASE + 7).contains(&V) => {
                self.Mode = (V - TAB_BASE) as usize;
                Context.ActiveTab.set(self.Mode);
                unsafe {
                    for B in &self.Tabs {
                        InvalidateRect(*B, null(), 0);
                    }
                }
                self.Columns();
                self.Refresh(Context, true);
            }
            SEARCH => self.Refresh(Context, true),
            WATCH => {
                if let Some(K) = self.SelectedKey {
                    if self.SelectedSeries.is_some()
                        || self.Pins.contains(&self.SelectedPath.to_lowercase())
                    {
                        return;
                    }
                    let mut S = self.Shared.lock().unwrap_or_else(|E| E.into_inner());
                    if !S.Watched.remove(&K) && S.Watched.len() < 16 {
                        S.Watched.insert(K);
                    }
                    S.Revision += 1;
                    drop(S);
                    self.Wake();
                    self.Refresh(Context, true);
                }
            }
            PIN => {
                if !self.SelectedPath.is_empty() && self.SelectedSeries.is_none() {
                    let P = self.SelectedPath.to_lowercase();
                    let mut S = self.Shared.lock().unwrap_or_else(|E| E.into_inner());
                    if S.PinnedPaths.remove(&P) {
                        if let Some(K) = self.SelectedKey {
                            S.Watched.remove(&K);
                        }
                    } else if S.PinnedPaths.len() < 16 {
                        S.PinnedPaths.insert(P);
                    }
                    S.PinsDirty = true;
                    S.Revision += 1;
                    drop(S);
                    self.Wake();
                    self.Refresh(Context, true);
                }
            }
            INSPECT => {
                if let Some(K) = self.SelectedKey {
                    if self.SelectedSeries.is_none() {
                        self.Shared
                            .lock()
                            .unwrap_or_else(|E| E.into_inner())
                            .InspectRequest = Some((K.Identity, self.SelectedPath.clone()));
                        self.Wake();
                    }
                }
                self.Inspector = inspector::Open(self.Window, self.Inspector, Context);
                inspector::Update(self.Inspector, self);
            }
            EXPORT => {
                self.Status = match self.ExportCsv(Context) {
                    Ok(P) => format!("Exported: {}", P.display()),
                    Err(E) => E,
                };
                unsafe {
                    InvalidateRect(self.Window, null(), 0);
                }
            }
            THEME => {
                self.ThemeMode = match self.ThemeMode {
                    ThemeMode::System => ThemeMode::Dark,
                    ThemeMode::Dark => ThemeMode::Light,
                    ThemeMode::Light => ThemeMode::System,
                };
                self.ApplyTheme(Context);
            }
            COMMIT => {
                let mut P = Context.Plot.borrow_mut();
                P.Commit = !P.Commit;
                drop(P);
                unsafe {
                    InvalidateRect(self.Chart, null(), 0);
                    InvalidateRect(self.MetricButtons[0], null(), 0);
                }
            }
            RAM => {
                let mut P = Context.Plot.borrow_mut();
                P.Ram = !P.Ram;
                drop(P);
                unsafe {
                    InvalidateRect(self.Chart, null(), 0);
                    InvalidateRect(self.MetricButtons[1], null(), 0);
                }
            }
            V if (RANGE_BASE..RANGE_BASE + 5).contains(&V) => {
                let I = (V - RANGE_BASE) as usize;
                Context.ActiveRange.set(I);
                Context.Plot.borrow_mut().Reset(RANGES[I]);
                self.RequestHistory(Context);
                unsafe {
                    for B in &self.RangeButtons {
                        InvalidateRect(*B, null(), 0);
                    }
                    InvalidateRect(self.Chart, null(), 0);
                }
            }
            RESET => {
                let R = Context.Plot.borrow().RangeMs;
                Context.Plot.borrow_mut().Reset(R);
                unsafe {
                    InvalidateRect(self.Chart, null(), 0);
                }
            }
            _ => {}
        }
    }
    fn UpdateView(&mut self) {
        unsafe {
            let State = self
                .Updater
                .as_ref()
                .map(|U| U.Snapshot())
                .unwrap_or(crate::updates::Status::Idle);
            let Available = self.Preferences.Updates
                && matches!(
                    &State,
                    crate::updates::Status::Available(_) | crate::updates::Status::Failed(_, _)
                );
            if let crate::updates::Status::Available(R) | crate::updates::Status::Failed(R, _) =
                &State
            {
                SetWindowTextW(self.Update, Wide(&format!("Update {}", R.Version)).as_ptr());
            }
            ShowWindow(self.Update, if Available { SW_SHOWNA } else { SW_HIDE });
            match State {
                crate::updates::Status::Staged if self.Preferences.Updates => {
                    if let Some(U) = &self.Updater {
                        *U.State.lock().unwrap_or_else(|E| E.into_inner()) =
                            crate::updates::Status::Idle;
                    }
                    match crate::lifecycle::StartMaintenance() {
                        Ok(()) => {
                            PostMessageW(self.Window, crate::lifecycle::EXIT_APP, 0, 0);
                        }
                        Err(E) => self.Status = E,
                    }
                }
                crate::updates::Status::Failed(_, E) => {
                    self.Status = format!("Update was not applied; click Update to retry: {E}")
                }
                crate::updates::Status::Unavailable(E) => {
                    crate::ui::Log(&format!("[TaskLens:Updates] {E}"));
                }
                _ => {}
            }
            InvalidateRect(self.Window, null(), 0);
            InvalidateRect(self.Update, null(), 0);
        }
    }
    fn ExportCsv(&self, C: &WindowContext) -> Result<std::path::PathBuf, String> {
        let D = if self.Smoke {
            std::path::PathBuf::from("artifacts")
        } else {
            DataDirectory().join("Exports")
        };
        std::fs::create_dir_all(&D).map_err(|E| E.to_string())?;
        let Path = D.join(format!("TaskLens-Timeline-{}.csv", UnixMs()));
        let mut F = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&Path)
            .map_err(|E| E.to_string())?;
        writeln!(F,"Application,UnixMs,PrivateCommitBytes,PrivateResidentBytes,MinimumCommitBytes,MaximumCommitBytes,ProcessCount,Complete,CompositionHash,BucketMembershipChanged,BucketHasUnavailable,LegacyCoverageUnknown").map_err(|E|E.to_string())?;
        for P in &C.Plot.borrow().Data {
            let S = P.Sample;
            writeln!(
                F,
                "{},{},{},{},{},{},{},{},0x{:016x},{},{},{}",
                CsvText(&self.SelectedName),
                S.UnixMs,
                S.PrivateBytes,
                S.ResidentBytes.map(|V| V.to_string()).unwrap_or_default(),
                P.Minimum,
                P.Maximum,
                S.ProcessCount,
                S.Complete,
                S.Composition,
                P.Flags & crate::storage::BUCKET_MEMBERSHIP != 0,
                P.Flags & crate::storage::BUCKET_INCOMPLETE != 0,
                P.Flags & crate::storage::LEGACY_INCOMPLETE != 0
            )
            .map_err(|E| E.to_string())?;
        }
        Ok(Path)
    }
}
fn Matches(P: &crate::model::ProcessRecord, F: &str) -> bool {
    F.is_empty()
        || P.Name.to_lowercase().contains(F)
        || P.Path
            .as_ref()
            .is_some_and(|P| P.to_lowercase().contains(F))
        || P.Identity.Pid.to_string().contains(F)
}
fn Rate(T: &Trend) -> String {
    T.BytesPerMinute
        .map(|R| {
            format!(
                "{:+.2} MiB{}",
                R / 1048576.0,
                if T.CompositionChanged { " *" } else { "" }
            )
        })
        .unwrap_or_else(|| {
            if T.HasGap {
                "Missing data"
            } else {
                "Collecting"
            }
            .into()
        })
}

unsafe fn ContextOf(Window: HWND) -> Option<&'static WindowContext> {
    unsafe { (GetWindowLongPtrW(Window, GWLP_USERDATA) as *const WindowContext).as_ref() }
}
unsafe fn ShowSessions(Window: HWND, C: &WindowContext) {
    unsafe {
        let (Choices, Selected, Button) = {
            let Ui = C.Ui.borrow();
            (Ui.HistoryOptions.clone(), Ui.SelectedSeries, Ui.Sessions)
        };
        let Menu = CreatePopupMenu();
        if Menu.is_null() {
            return;
        }
        AppendMenuW(
            Menu,
            MF_STRING | if Selected.is_none() { MF_CHECKED } else { 0 },
            1,
            Wide("Live recording").as_ptr(),
        );
        for (I, S) in Choices.iter().enumerate() {
            let Label = format!("{} · PID {}", Timestamp(S.StartedUnixMs), S.Pid);
            AppendMenuW(
                Menu,
                MF_STRING
                    | if Selected == Some(S.Id) {
                        MF_CHECKED
                    } else {
                        0
                    },
                I + 2,
                Wide(&Label).as_ptr(),
            );
        }
        let mut R: RECT = zeroed();
        GetWindowRect(Button, &mut R);
        let Id = TrackPopupMenu(
            Menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            R.left,
            R.bottom,
            0,
            Window,
            null(),
        );
        DestroyMenu(Menu);
        if Id > 0 {
            let mut Ui = C.Ui.borrow_mut();
            Ui.HistorySerial = 0;
            Ui.SelectedSeries = if Id == 1 {
                None
            } else {
                Choices.get(Id as usize - 2).map(|S| S.Id)
            };
            Ui.UpdateSessions();
            C.Plot.borrow_mut().End = None;
            Ui.RequestHistory(C);
            Ui.Refresh(C, true);
        }
    }
}
fn Coordinate(Value: isize) -> (i32, i32) {
    (
        (Value as u16 as i16) as i32,
        ((Value as u32 >> 16) as u16 as i16) as i32,
    )
}

unsafe extern "system" fn HeaderProc(
    Window: HWND,
    Message: u32,
    W: usize,
    L: isize,
    _Id: usize,
    Data: usize,
) -> isize {
    unsafe {
        let C = &*(Data as *const WindowContext);
        if Message == WM_PAINT || Message == WM_PRINTCLIENT {
            let mut Paint: PAINTSTRUCT = zeroed();
            let Dc = if Message == WM_PAINT {
                BeginPaint(Window, &mut Paint)
            } else {
                W as HDC
            };
            let P = C.Palette.get();
            let mut R: RECT = zeroed();
            GetClientRect(Window, &mut R);
            Fill(Dc, &R, P.Background);
            let Count = SendMessageW(Window, HDM_GETITEMCOUNT, 0, 0);
            for I in 0..Count.max(0) as usize {
                let mut R: RECT = zeroed();
                SendMessageW(Window, HDM_GETITEMRECT, I, (&mut R as *mut RECT) as isize);
                let mut Buffer = [0u16; 128];
                let mut Item: HDITEMW = zeroed();
                Item.mask = HDI_TEXT;
                Item.pszText = Buffer.as_mut_ptr();
                Item.cchTextMax = 128;
                SendMessageW(
                    Window,
                    HDM_GETITEMW,
                    I,
                    (&mut Item as *mut HDITEMW) as isize,
                );
                let N = Buffer.iter().position(|V| *V == 0).unwrap_or(128);
                R.left += 8;
                Text(
                    Dc,
                    C.Font.get(),
                    P.Muted,
                    &String::from_utf16_lossy(&Buffer[..N]),
                    R,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }
            if Message == WM_PAINT {
                EndPaint(Window, &Paint);
            }
            return 0;
        }
        DefSubclassProc(Window, Message, W, L)
    }
}

fn PaintMain(Ui: &UiState, C: &WindowContext, Dc: HDC) {
    unsafe {
        let G = C.Geometry.get();
        let P = C.Palette.get();
        let S = |V| Ui.S(V);
        let M = S(16);
        let Width = G.Width;
        Fill(
            Dc,
            &RECT {
                left: 0,
                top: 0,
                right: Width,
                bottom: G.Height,
            },
            P.Background,
        );
        let CardWidth = (Width - 2 * M - 2 * S(8)) / 3;
        let Sys = &Ui.Snapshot.System;
        let Physical = if Sys.TotalPhysicalBytes > 0 {
            format!(
                "{:.1}%",
                100.0 * (1.0 - Sys.AvailableBytes as f64 / Sys.TotalPhysicalBytes as f64)
            )
        } else {
            "Unavailable".into()
        };
        let Accessible = Ui
            .Snapshot
            .Processes
            .iter()
            .filter(|P| P.Memory.is_some())
            .count();
        let Cards = [
            (
                "Physical memory",
                Physical,
                if Sys.TotalPhysicalBytes > 0 {
                    format!("{} available", FormatBytes(Sys.AvailableBytes))
                } else {
                    "System query unavailable".into()
                },
            ),
            (
                "System commit",
                if Sys.CommitLimitBytes > 0 {
                    FormatBytes(Sys.CommitBytes)
                } else {
                    "Unavailable".into()
                },
                if Sys.CommitLimitBytes > 0 {
                    format!("of {}", FormatBytes(Sys.CommitLimitBytes))
                } else {
                    "System query unavailable".into()
                },
            ),
            (
                "Processes",
                Ui.Snapshot.Processes.len().to_string(),
                format!("{Accessible} accessible"),
            ),
        ];
        for (I, (Title, Value, Sub)) in Cards.iter().enumerate() {
            let X = M + I as i32 * (CardWidth + S(8));
            Rounded(
                Dc,
                &RECT {
                    left: X,
                    top: S(10),
                    right: X + CardWidth,
                    bottom: S(80),
                },
                P.Surface,
                S(8),
            );
            Text(
                Dc,
                C.Font.get(),
                P.Muted,
                Title,
                RECT {
                    left: X + S(12),
                    top: S(17),
                    right: X + CardWidth - S(8),
                    bottom: S(36),
                },
                DT_SINGLELINE,
            );
            Text(
                Dc,
                C.Bold.get(),
                P.Text,
                Value,
                RECT {
                    left: X + S(12),
                    top: S(36),
                    right: X + CardWidth - S(8),
                    bottom: S(57),
                },
                DT_SINGLELINE,
            );
            Text(
                Dc,
                C.Font.get(),
                P.Muted,
                Sub,
                RECT {
                    left: X + S(12),
                    top: S(58),
                    right: X + CardWidth - S(8),
                    bottom: S(78),
                },
                DT_SINGLELINE | DT_END_ELLIPSIS,
            );
        }
        let D = G.DetailTop;
        Rounded(
            Dc,
            &RECT {
                left: M,
                top: D,
                right: Width - M,
                bottom: G.Height - S(29),
            },
            P.Surface,
            S(9),
        );
        Text(
            Dc,
            C.Bold.get(),
            P.Text,
            if Ui.SelectedName.is_empty() {
                "Select an application"
            } else {
                &Ui.SelectedName
            },
            RECT {
                left: M + S(12),
                top: D + S(13),
                right: Width - M - S(300),
                bottom: D + S(37),
            },
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let Last = C.Plot.borrow().Data.last().cloned();
        let Commit = Last
            .as_ref()
            .filter(|V| V.Sample.Complete)
            .map(|V| V.Sample.PrivateBytes);
        let Delta = Ui.SelectedKey.and_then(|K| {
            if K.IsApplication {
                Ui.Snapshot.Changes.get(&K.Identity).and_then(|V| V.Total)
            } else {
                let mut It = Ui.Points.iter().rev().filter(|S| S.Complete);
                let A = It.next()?;
                let B = It.next()?;
                Some(A.PrivateBytes as i128 - B.PrivateBytes as i128)
            }
        });
        let Column = M + (Width - 2 * M) / 2;
        Text(
            Dc,
            C.Font.get(),
            P.Muted,
            "Private commit",
            RECT {
                left: M + S(12),
                top: D + S(44),
                right: Column,
                bottom: D + S(63),
            },
            DT_SINGLELINE,
        );
        Text(
            Dc,
            C.Large.get(),
            P.Accent,
            &Memory(Commit, true),
            RECT {
                left: M + S(12),
                top: D + S(64),
                right: Column,
                bottom: D + S(91),
            },
            DT_SINGLELINE,
        );
        Text(
            Dc,
            C.Font.get(),
            P.Muted,
            "Change since previous observation",
            RECT {
                left: Column,
                top: D + S(44),
                right: Width - M - S(8),
                bottom: D + S(63),
            },
            DT_SINGLELINE,
        );
        Text(
            Dc,
            C.Large.get(),
            P.Warning,
            &Signed(if Ui.SelectedSeries.is_none() {
                Delta
            } else {
                None
            }),
            RECT {
                left: Column,
                top: D + S(64),
                right: Width - M - S(8),
                bottom: D + S(91),
            },
            DT_SINGLELINE,
        );
        let Evidence = Ui
            .SelectedKey
            .and_then(|K| Ui.Snapshot.Changes.get(&K.Identity))
            .map(|V| {
                format!(
                    "Continuing {} · added {} ({}) · removed {} ({})",
                    Signed(V.Continuing),
                    Signed(V.Added),
                    V.AddedCount,
                    Signed(V.Removed),
                    V.RemovedCount
                )
            })
            .unwrap_or_else(|| Ui.Evidence.clone());
        let Below = G.GraphTop + G.GraphHeight + S(5);
        Text(
            Dc,
            C.Font.get(),
            P.Text,
            &Evidence,
            RECT {
                left: M + S(12),
                top: Below,
                right: Width - M - S(12),
                bottom: Below + S(22),
            },
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let Note = if Ui.Status.is_empty() {
            if Ui.RequestPending {
                "Loading local history…"
            } else {
                "Wheel: zoom · middle-drag: pan · drag: select interval · Inspect: full evidence. Growth is not proof of a leak."
            }
        } else {
            &Ui.Status
        };
        Text(
            Dc,
            C.Font.get(),
            P.Muted,
            Note,
            RECT {
                left: M + S(12),
                top: Below + S(23),
                right: Width - M - S(12),
                bottom: Below + S(44),
            },
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let Own = Ui
            .Snapshot
            .Processes
            .iter()
            .find(|P| P.Identity.Pid == std::process::id())
            .and_then(|P| P.Memory);
        let Foot = format!(
            "● Monitoring · Read-only · 5s / watched 1s   |   History {} · scan {} ms · UI {} ms",
            FormatBytes(Ui.HistoryBytes as u64),
            Ui.CollectionMs,
            Ui.UiMs
        );
        Text(
            Dc,
            C.Font.get(),
            P.Muted,
            &Foot,
            RECT {
                left: M,
                top: G.Height - S(24),
                right: Width - S(220),
                bottom: G.Height,
            },
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let OwnText = format!(
            "{} private RAM",
            Own.and_then(|V| V.PrivateResidentBytes)
                .map(FormatBytes)
                .unwrap_or_else(|| "Unavailable".into())
        );
        Text(
            Dc,
            C.Font.get(),
            P.Muted,
            &OwnText,
            RECT {
                left: Width - S(215),
                top: G.Height - S(24),
                right: Width - M,
                bottom: G.Height,
            },
            DT_RIGHT | DT_SINGLELINE,
        );
    }
}

unsafe fn DrawButton(C: &WindowContext, Item: &DRAWITEMSTRUCT) {
    unsafe {
        let Id = Item.CtlID as i32;
        let P = C.Palette.get();
        let Active = if (TAB_BASE..TAB_BASE + 7).contains(&Id) {
            Id - TAB_BASE == C.ActiveTab.get() as i32
        } else if (RANGE_BASE..RANGE_BASE + 5).contains(&Id) {
            Id - RANGE_BASE == C.ActiveRange.get() as i32
        } else if Id == COMMIT {
            C.Plot.borrow().Commit
        } else if Id == RAM {
            C.Plot.borrow().Ram
        } else {
            false
        };
        Fill(
            Item.hDC,
            &Item.rcItem,
            if Id >= TAB_BASE && Id < TAB_BASE + 7 {
                P.Background
            } else {
                P.Surface
            },
        );
        if Active {
            Rounded(Item.hDC, &Item.rcItem, P.Selection, 5);
        }
        let mut B = [0u16; 128];
        let N = GetWindowTextW(Item.hwndItem, B.as_mut_ptr(), 128).max(0) as usize;
        Text(
            Item.hDC,
            C.Font.get(),
            if Item.itemState & ODS_DISABLED != 0 {
                P.Muted
            } else if Active {
                if P.HighContrast {
                    P.SelectionText
                } else if Id == RAM {
                    P.Green
                } else {
                    P.Accent
                }
            } else {
                P.Text
            },
            &String::from_utf16_lossy(&B[..N]),
            Item.rcItem,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        if Item.itemState & ODS_FOCUS != 0 {
            let mut R = Item.rcItem;
            InflateRect(&mut R, -3, -3);
            DrawFocusRect(Item.hDC, &R);
        }
    }
}

unsafe extern "system" fn ChartProc(Window: HWND, Message: u32, W: usize, L: isize) -> isize {
    unsafe {
        let Some(C) = ContextOf(GetParent(Window)) else {
            return DefWindowProcW(Window, Message, W, L);
        };
        match Message {
            WM_PAINT | WM_PRINTCLIENT => {
                let mut Paint: PAINTSTRUCT = zeroed();
                let Dc = if Message == WM_PAINT {
                    BeginPaint(Window, &mut Paint)
                } else {
                    W as HDC
                };
                C.Plot
                    .borrow_mut()
                    .Draw(Window, Dc, C.Palette.get(), C.Font.get());
                if Message == WM_PAINT {
                    EndPaint(Window, &Paint);
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_MOUSEMOVE => {
                let (X, _) = Coordinate(L);
                let mut Plot = C.Plot.borrow_mut();
                Plot.Hover = Some(X);
                if let Some((Start, End, Span)) = Plot.Drag {
                    let mut R: RECT = zeroed();
                    GetClientRect(Window, &mut R);
                    Plot.End = Some(
                        (End as f64
                            - (X - Start) as f64 / (R.right - 92).max(1) as f64 * Span as f64)
                            .max(0.0) as u64,
                    );
                }
                drop(Plot);
                let mut Track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: Window,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut Track);
                InvalidateRect(Window, null(), 0);
                0
            }
            WM_MOUSELEAVE => {
                C.Plot.borrow_mut().Hover = None;
                InvalidateRect(Window, null(), 0);
                0
            }
            WM_MOUSEWHEEL => {
                C.Plot.borrow_mut().Zoom(((W >> 16) as u16 as i16) > 0);
                PostMessageW(GetParent(Window), GRAPH_CHANGED, 0, 0);
                InvalidateRect(Window, null(), 0);
                0
            }
            WM_MBUTTONDOWN => {
                SetFocus(Window);
                SetCapture(Window);
                let (X, _) = Coordinate(L);
                let mut P = C.Plot.borrow_mut();
                let (_, End) = P.Window();
                P.Drag = Some((X, End, P.RangeMs));
                0
            }
            WM_LBUTTONDOWN => {
                SetFocus(Window);
                SetCapture(Window);
                C.Plot.borrow_mut().Selection = Some(Coordinate(L).0);
                0
            }
            WM_LBUTTONUP => {
                let mut P = C.Plot.borrow_mut();
                if let Some(Start) = P.Selection.take() {
                    let End = Coordinate(L).0;
                    if (Start - End).abs() > 8 {
                        let mut R: RECT = zeroed();
                        GetClientRect(Window, &mut R);
                        let Scale = GetDpiForWindow(Window).max(96) as f64 / 96.0;
                        let A = P.TimeAt(Start, R.right, Scale);
                        let B = P.TimeAt(End, R.right, Scale);
                        P.RangeMs = A.abs_diff(B).max(30_000);
                        P.End = Some(A.max(B));
                    }
                }
                drop(P);
                ReleaseCapture();
                PostMessageW(GetParent(Window), GRAPH_CHANGED, 0, 0);
                InvalidateRect(Window, null(), 0);
                0
            }
            WM_MBUTTONUP => {
                C.Plot.borrow_mut().Drag = None;
                ReleaseCapture();
                PostMessageW(GetParent(Window), GRAPH_CHANGED, 0, 0);
                0
            }
            WM_CAPTURECHANGED => {
                let mut P = C.Plot.borrow_mut();
                P.Drag = None;
                P.Selection = None;
                0
            }
            WM_GETDLGCODE => DLGC_WANTARROWS as isize,
            WM_KEYDOWN => {
                let mut P = C.Plot.borrow_mut();
                match W {
                    0x25 => P.Pan(-0.2),
                    0x27 => P.Pan(0.2),
                    0x24 => {
                        let R = P.RangeMs;
                        P.Reset(R);
                    }
                    0x6B | 0xBB => P.Zoom(true),
                    0x6D | 0xBD => P.Zoom(false),
                    _ => return DefWindowProcW(Window, Message, W, L),
                }
                drop(P);
                PostMessageW(GetParent(Window), GRAPH_CHANGED, 0, 0);
                InvalidateRect(Window, null(), 0);
                0
            }
            _ => DefWindowProcW(Window, Message, W, L),
        }
    }
}

unsafe extern "system" fn WindowProc(Window: HWND, Message: u32, W: usize, L: isize) -> isize {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        Dispatch(Window, Message, W, L)
    })) {
        Ok(R) => R,
        Err(_) => {
            Log("[TaskLens:UI] A native callback failed; closing quietly.");
            unsafe {
                PostQuitMessage(1);
            }
            0
        }
    }
}
unsafe fn Dispatch(Window: HWND, Message: u32, W: usize, L: isize) -> isize {
    unsafe {
        if Message == WM_NCCREATE {
            let Create = &*(L as *const CREATESTRUCTW);
            SetWindowLongPtrW(Window, GWLP_USERDATA, Create.lpCreateParams as isize);
        }
        let Some(C) = ContextOf(Window) else {
            return DefWindowProcW(Window, Message, W, L);
        };
        match Message {
            V if V != 0 && V == C.TaskbarCreated.get() => {
                PostMessageW(Window, COMMAND, TRAY_RESET as usize, 0);
                0
            }
            crate::lifecycle::PREFERENCES_CHANGED => {
                let mut Ui = C.Ui.borrow_mut();
                let Old = Ui.Preferences;
                Ui.Preferences = crate::lifecycle::Preferences::Load();
                if Ui.Preferences.Background != Old.Background {
                    if Ui.Preferences.Background {
                        Ui.TrayAvailable = tray::Set(Window, true);
                    } else {
                        tray::Set(Window, false);
                        Ui.TrayAvailable = false;
                    }
                }
                if !Ui.Preferences.Updates
                    && let Some(U) = &Ui.Updater
                {
                    U.Cancel();
                }
                Ui.UpdateView();
                0
            }
            crate::updates::READY => {
                C.Ui.borrow_mut().UpdateView();
                0
            }
            crate::lifecycle::EXIT_APP => {
                DestroyWindow(Window);
                0
            }
            tray::CALLBACK => {
                match L as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        ShowWindow(Window, SW_RESTORE);
                        SetForegroundWindow(Window);
                        PostMessageW(Window, DATA_READY, 0, 0);
                    }
                    WM_RBUTTONUP => tray::Menu(Window, C),
                    _ => {}
                }
                0
            }
            WM_SIZE => {
                PostMessageW(Window, LAYOUT, 0, 0);
                0
            }
            WM_GETMINMAXINFO => {
                let Info = &mut *(L as *mut MINMAXINFO);
                let Scale = GetDpiForWindow(Window).max(96) as i32;
                Info.ptMinTrackSize = POINT {
                    x: 820 * Scale / 96,
                    y: 760 * Scale / 96,
                };
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT | WM_PRINTCLIENT => {
                let mut Paint: PAINTSTRUCT = zeroed();
                let Dc = if Message == WM_PAINT {
                    BeginPaint(Window, &mut Paint)
                } else {
                    W as HDC
                };
                PaintMain(&C.Ui.borrow(), C, Dc);
                if Message == WM_PAINT {
                    EndPaint(Window, &Paint);
                }
                0
            }
            WM_PRINT => {
                if L as i32 & PRF_CLIENT != 0 {
                    PaintMain(&C.Ui.borrow(), C, W as HDC);
                }
                if L as i32 & PRF_CHILDREN != 0 {
                    let Dc = W as HDC;
                    let mut Child = GetWindow(Window, GW_CHILD);
                    while !Child.is_null() {
                        if GetWindowLongW(Child, GWL_STYLE) as u32 & WS_VISIBLE != 0 {
                            let mut R: RECT = zeroed();
                            GetWindowRect(Child, &mut R);
                            let mut Point = POINT {
                                x: R.left,
                                y: R.top,
                            };
                            ScreenToClient(Window, &mut Point);
                            let Saved = SaveDC(Dc);
                            SetViewportOrgEx(Dc, Point.x, Point.y, null_mut());
                            SendMessageW(
                                Child,
                                WM_PRINT,
                                W,
                                (PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize,
                            );
                            RestoreDC(Dc, Saved);
                        }
                        Child = GetWindow(Child, GW_HWNDNEXT);
                    }
                }
                0
            }
            WM_DRAWITEM => {
                DrawButton(C, &*(L as *const DRAWITEMSTRUCT));
                1
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                SetTextColor(W as HDC, C.Palette.get().Text);
                SetBkColor(W as HDC, C.Palette.get().Surface);
                C.SurfaceBrush.get() as isize
            }
            WM_COMMAND => {
                let Id = (W & 0xffff) as i32;
                let Code = (W >> 16) as u32;
                if Id != SEARCH || Code == EN_CHANGE {
                    PostMessageW(Window, COMMAND, Id as usize, 0);
                }
                0
            }
            WM_NOTIFY => {
                let Header = &*(L as *const NMHDR);
                if Header.hwndFrom != C.List.get() {
                    return DefWindowProcW(Window, Message, W, L);
                }
                match Header.code {
                    LVN_GETDISPINFOW => {
                        let Info = &mut *(L as *mut NMLVDISPINFOW);
                        let Rows = C.Projection.borrow();
                        if let Some(Row) = Rows.get(Info.item.iItem.max(0) as usize) {
                            if Info.item.mask & LVIF_TEXT != 0
                                && !Info.item.pszText.is_null()
                                && Info.item.cchTextMax > 0
                            {
                                let Text = Wide(
                                    Row.Cells
                                        .get(Info.item.iSubItem.max(0) as usize)
                                        .map(String::as_str)
                                        .unwrap_or(""),
                                );
                                let Count = Text
                                    .len()
                                    .saturating_sub(1)
                                    .min(Info.item.cchTextMax.saturating_sub(1) as usize);
                                std::ptr::copy_nonoverlapping(
                                    Text.as_ptr(),
                                    Info.item.pszText,
                                    Count,
                                );
                                *Info.item.pszText.add(Count) = 0;
                            }
                            Info.item.iImage = Row.Icon;
                            Info.item.iIndent = Row.Depth as i32;
                        }
                        0
                    }
                    NM_CUSTOMDRAW => {
                        let Draw = &mut *(L as *mut NMLVCUSTOMDRAW);
                        if Draw.nmcd.dwDrawStage == CDDS_PREPAINT {
                            return CDRF_NOTIFYITEMDRAW as isize;
                        }
                        if Draw.nmcd.dwDrawStage == CDDS_ITEMPREPAINT {
                            let P = C.Palette.get();
                            let Selected = Draw.nmcd.dwItemSpec as i32 == C.SelectedIndex.get();
                            Draw.clrText = if Selected { P.SelectionText } else { P.Text };
                            Draw.clrTextBk = if Selected { P.Selection } else { P.Background };
                            return CDRF_NEWFONT as isize;
                        }
                        CDRF_DODEFAULT as isize
                    }
                    LVN_KEYDOWN => {
                        let Key = &*(L as *const NMLVKEYDOWN);
                        if Key.wVKey == 0x27 || Key.wVKey == 0x25 {
                            let Row = C
                                .Projection
                                .borrow()
                                .get(C.SelectedIndex.get().max(0) as usize)
                                .cloned();
                            if let Some(Row) = Row.filter(|R| R.Expandable) {
                                *C.PendingSelection.borrow_mut() = Some(Row.Selection);
                                PostMessageW(Window, COMMAND, 310, 0);
                            }
                        } else if Key.wVKey == 0x0D {
                            PostMessageW(Window, COMMAND, INSPECT as usize, 0);
                        }
                        0
                    }
                    LVN_ITEMCHANGED => {
                        let Info = &*(L as *const NMLISTVIEW);
                        if !C.Updating.get()
                            && Info.uNewState & LVIS_SELECTED != 0
                            && Info.uOldState & LVIS_SELECTED == 0
                        {
                            let Selected = C
                                .Projection
                                .borrow()
                                .get(Info.iItem.max(0) as usize)
                                .map(|R| R.Selection.clone());
                            *C.PendingSelection.borrow_mut() = Selected;
                            PostMessageW(Window, SELECT, 0, 0);
                        }
                        0
                    }
                    LVN_COLUMNCLICK => {
                        let Info = &*(L as *const NMLISTVIEW);
                        PostMessageW(Window, COMMAND, 300 + Info.iSubItem.max(0) as usize, 0);
                        0
                    }
                    NM_CLICK | NM_DBLCLK => {
                        let Info = &*(L as *const NMITEMACTIVATE);
                        let Row = C
                            .Projection
                            .borrow()
                            .get(Info.iItem.max(0) as usize)
                            .cloned();
                        if let Some(Row) = Row {
                            if Row.Expandable && (Header.code == NM_DBLCLK || Info.ptAction.x < 55)
                            {
                                *C.PendingSelection.borrow_mut() = Some(Row.Selection);
                                PostMessageW(Window, COMMAND, 310, 0);
                            } else if Header.code == NM_DBLCLK {
                                PostMessageW(Window, COMMAND, INSPECT as usize, 0);
                            }
                        }
                        0
                    }
                    NM_RCLICK => {
                        let Menu = CreatePopupMenu();
                        for (Id, Text) in [
                            (INSPECT, "Inspect evidence"),
                            (WATCH, "Toggle watch"),
                            (PIN, "Toggle pin"),
                            (TAB_BASE + 2, "Application timeline"),
                            (EXPORT, "Export timeline CSV"),
                        ] {
                            AppendMenuW(Menu, MF_STRING, Id as usize, Wide(Text).as_ptr());
                        }
                        let mut Point: POINT = zeroed();
                        GetCursorPos(&mut Point);
                        let Id = TrackPopupMenu(
                            Menu,
                            TPM_RETURNCMD | TPM_RIGHTBUTTON,
                            Point.x,
                            Point.y,
                            0,
                            Window,
                            null(),
                        );
                        DestroyMenu(Menu);
                        if Id > 0 {
                            PostMessageW(Window, COMMAND, Id as usize, 0);
                        }
                        0
                    }
                    _ => 0,
                }
            }
            COMMAND => {
                if W == SESSIONS as usize {
                    ShowSessions(Window, C);
                    return 0;
                }
                if W == tray::SHOW as usize {
                    ShowWindow(Window, SW_RESTORE);
                    SetForegroundWindow(Window);
                    PostMessageW(Window, DATA_READY, 0, 0);
                    return 0;
                }
                let mut Ui = C.Ui.borrow_mut();
                if (300..305).contains(&W) {
                    let Sort = W - 300;
                    Ui.Descending = if Ui.Sort == Sort {
                        !Ui.Descending
                    } else {
                        Sort != 0
                    };
                    Ui.Sort = Sort;
                    Ui.Refresh(C, true);
                } else if W == 310 {
                    let Selected = C.PendingSelection.borrow_mut().take();
                    if let Some(Selection::Series(K)) = Selected {
                        if !Ui.Expanded.remove(&K.Identity) {
                            Ui.Expanded.insert(K.Identity);
                        }
                        Ui.Refresh(C, true);
                    }
                } else {
                    Ui.Command(W as i32, C);
                }
                0
            }
            SELECT => {
                let Selection = C.PendingSelection.borrow_mut().take();
                if let Some(S) = Selection {
                    C.Ui.borrow_mut().Select(S, C);
                }
                0
            }
            DATA_READY => {
                if IsIconic(Window) == 0 && IsWindowVisible(Window) != 0 {
                    C.Ui.borrow_mut().Refresh(C, false);
                }
                0
            }
            GRAPH_CHANGED => {
                C.Ui.borrow_mut().RequestHistory(C);
                0
            }
            LAYOUT => {
                C.Ui.borrow().Layout(C);
                if IsIconic(Window) == 0 && IsWindowVisible(Window) != 0 {
                    C.Ui.borrow_mut().Refresh(C, false);
                }
                0
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                C.Ui.borrow().ApplyTheme(C);
                0
            }
            WM_DPICHANGED => {
                let R = &*(L as *const RECT);
                SetWindowPos(
                    Window,
                    null_mut(),
                    R.left,
                    R.top,
                    R.right - R.left,
                    R.bottom - R.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let Ui = C.Ui.borrow();
                Ui.SetFonts(C);
                Ui.Layout(C);
                Ui.Columns();
                0
            }
            WM_LBUTTONDOWN => {
                let (_, Y) = Coordinate(L);
                if (Y - C.Geometry.get().Split).abs() < 12 {
                    C.Ui.borrow_mut().Dragging = true;
                    SetCapture(Window);
                }
                0
            }
            WM_MOUSEMOVE => {
                let (_, Y) = Coordinate(L);
                let mut Ui = C.Ui.borrow_mut();
                if Ui.Dragging {
                    let G = C.Geometry.get();
                    Ui.Ratio = ((Y - Ui.S(145)) as f64
                        / (G.Height - Ui.S(145 + 28 + 340)).max(1) as f64
                        * 0.42)
                        .clamp(0.12, 0.85);
                    Ui.Layout(C);
                }
                0
            }
            WM_LBUTTONUP => {
                C.Ui.borrow_mut().Dragging = false;
                ReleaseCapture();
                0
            }
            WM_TIMER => {
                C.Ui.borrow_mut().SmokeStep(C);
                0
            }
            SMOKE_RESIZE => {
                let Size = if W % 3 == 0 {
                    (820, 760)
                } else if W % 3 == 1 {
                    (1280, 1000)
                } else {
                    (1040, 920)
                };
                SetWindowPos(
                    Window,
                    null_mut(),
                    0,
                    0,
                    Size.0,
                    Size.1,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                C.Ui.borrow().Layout(C);
                let Chart = C.Ui.borrow().Chart;
                let Dc = GetDC(Chart);
                SendMessageW(Chart, WM_PRINTCLIENT, Dc as usize, 0);
                ReleaseDC(Chart, Dc);
                0
            }
            SMOKE_CAPTURE => {
                FinishSmoke(Window, C);
                0
            }
            SMOKE_LIFECYCLE => {
                let mut Passed = true;
                for Mode in [crate::setup::Mode::Install, crate::setup::Mode::Preferences] {
                    match crate::setup::Open(Window, Mode) {
                        Ok(H) => {
                            for Id in [
                                crate::setup::BACKGROUND,
                                crate::setup::UPDATES,
                                crate::setup::AUTOSTART,
                            ] {
                                let Control = GetDlgItem(H, Id);
                                Passed &= !Control.is_null();
                                SendMessageW(Control, BM_SETCHECK, BST_CHECKED as usize, 0);
                                Passed &= SendMessageW(Control, BM_GETCHECK, 0, 0)
                                    == BST_CHECKED as isize;
                            }
                            let _ = capture::CaptureWindow(
                                H,
                                std::path::Path::new(if Mode == crate::setup::Mode::Install {
                                    "artifacts/SetupSmoke.bmp"
                                } else {
                                    "artifacts/PreferencesSmoke.bmp"
                                }),
                            );
                            // Cancel both windows: never install or write sign-in settings.
                            SendMessageW(H, WM_CLOSE, 0, 0);
                            Passed &= IsWindow(H) == 0;
                        }
                        Err(_) => Passed = false,
                    }
                }
                {
                    let mut Ui = C.Ui.borrow_mut();
                    Ui.Smoke = false;
                    Ui.Preferences.Background = true;
                    Ui.TrayAvailable = true;
                }
                // Exercise close-to-tray policy on the isolated desktop. No shell
                // icon is registered by tests on the user's actual desktop.
                SendMessageW(Window, WM_CLOSE, 0, 0);
                Passed &= IsWindow(Window) != 0 && IsWindowVisible(Window) == 0;
                {
                    let mut Ui = C.Ui.borrow_mut();
                    Ui.Smoke = true;
                    Ui.Preferences = Default::default();
                    Ui.TrayAvailable = false;
                    let Client = crate::updates::Client::New(Window);
                    *Client.State.lock().unwrap_or_else(|E| E.into_inner()) =
                        crate::updates::Status::Available(crate::updates::Release {
                            Version: "v99.0.0".into(),
                            Url: String::new(),
                            Digest: String::new(),
                            Size: 1,
                        });
                    Ui.Updater = Some(Client);
                    Ui.Preferences.Updates = true;
                }
                ShowWindow(Window, SW_SHOWNOACTIVATE);
                {
                    let mut Ui = C.Ui.borrow_mut();
                    Ui.UpdateView();
                    Passed &= IsWindowVisible(Ui.Update) != 0;
                    Ui.Preferences.Updates = false;
                    Ui.UpdateView();
                    Passed &= IsWindowVisible(Ui.Update) == 0;
                    Ui.Updater = None;
                    Ui.SmokeLifecyclePassed = Passed;
                }
                PostMessageW(Window, DATA_READY, 0, 0);
                0
            }
            WM_CLOSE => {
                let (Hide, Inspector, Setup) = {
                    let Ui = C.Ui.borrow();
                    (
                        !Ui.Smoke && Ui.Preferences.Background && Ui.TrayAvailable,
                        Ui.Inspector,
                        Ui.SetupWindow,
                    )
                };
                if Hide {
                    if IsWindow(Inspector) != 0 {
                        ShowWindow(Inspector, SW_HIDE);
                    }
                    if IsWindow(Setup) != 0 {
                        ShowWindow(Setup, SW_HIDE);
                    }
                    ShowWindow(Window, SW_HIDE);
                    C.Plot.borrow_mut().Release();
                } else {
                    DestroyWindow(Window);
                }
                0
            }
            WM_DESTROY => {
                tray::Set(Window, false);
                let Updater = C.Ui.borrow_mut().Updater.take();
                drop(Updater);
                PostQuitMessage(0);
                0
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(Window, GWLP_USERDATA, 0);
                DefWindowProcW(Window, Message, W, L)
            }
            _ => DefWindowProcW(Window, Message, W, L),
        }
    }
}

impl UiState {
    fn SmokeStep(&mut self, C: &WindowContext) {
        if !self.Smoke {
            return;
        }
        self.Refresh(C, false);
        if self.Started.elapsed().as_secs() > 5 {
            unsafe {
                PostMessageW(
                    self.Window,
                    SMOKE_RESIZE,
                    if self.Started.elapsed().as_secs() + 2 >= self.SmokeDuration {
                        2
                    } else {
                        self.Started.elapsed().as_millis() as usize / 500
                    },
                    0,
                );
            }
        }
        if !self.SmokeWatched
            && let Some(P) = self
                .Snapshot
                .Processes
                .iter()
                .find(|P| P.Identity.Pid == std::process::id())
        {
            let K = SeriesKey {
                Identity: P.Identity,
                IsApplication: false,
            };
            self.Select(Selection::Series(K), C);
            self.Command(WATCH, C);
            self.SmokeWatched = true;
        }
        if !self.SmokeChecks && self.Started.elapsed().as_secs() >= 4 && self.SmokeWatched {
            self.SmokeChecks = true;
            let mut Passed = true;
            for Mode in 0..7 {
                self.Command(TAB_BASE + Mode, C);
            }
            self.Command(TAB_BASE, C);
            unsafe {
                SetWindowTextW(self.Search, Wide("TaskLens-No-Such-Process-98765").as_ptr());
            }
            self.Refresh(C, true);
            Passed &= self.Rows.is_empty();
            unsafe {
                SetWindowTextW(self.Search, Wide("").as_ptr());
            }
            self.Refresh(C, true);
            Passed &= !self.Rows.is_empty();
            self.Command(INSPECT, C);
            Passed &= unsafe { IsWindow(self.Inspector) != 0 };
            // A forced WM_PRINT capture repaints stale controls and would hide
            // this regression. Check real update regions before any interaction.
            let mut Targets = self
                .Tabs
                .iter()
                .chain(self.RangeButtons.iter())
                .chain(self.MetricButtons.iter())
                .copied()
                .collect::<Vec<_>>();
            Targets.extend([
                self.Search,
                self.List,
                self.Chart,
                self.Watch,
                self.Pin,
                self.Inspect,
                self.Export,
                self.Theme,
                self.Settings,
                self.Sessions,
                self.Inspector,
            ]);
            unsafe {
                Targets.extend([
                    SendMessageW(self.List, LVM_GETHEADER, 0, 0) as HWND,
                    GetDlgItem(self.Inspector, 1),
                ]);
            }
            self.SmokeThemePassed = true;
            for Mode in [
                ThemeMode::Light,
                ThemeMode::Dark,
                ThemeMode::Light,
                ThemeMode::Dark,
            ] {
                unsafe {
                    for H in &Targets {
                        ValidateRect(*H, null());
                    }
                }
                self.ThemeMode = Mode;
                self.ApplyTheme(C);
                unsafe {
                    for H in &Targets {
                        if H.is_null() || GetUpdateRect(*H, null_mut(), 0) == 0 {
                            self.SmokeThemePassed = false;
                            Log(&format!(
                                "[TaskLens:Theme] Control {} was not invalidated after theme switch",
                                GetDlgCtrlID(*H)
                            ));
                        }
                    }
                }
            }
            Passed &= self.SmokeThemePassed;
            self.Sort = 2;
            self.Descending = false;
            self.Refresh(C, true);
            Passed &= self
                .Rows
                .windows(2)
                .all(|W| W[0].Values[1] <= W[1].Values[1]);
            self.Sort = 1;
            self.Descending = true;
            let Saved = {
                self.Shared
                    .lock()
                    .unwrap_or_else(|E| E.into_inner())
                    .StoredSeries
                    .first()
                    .cloned()
            };
            let Restore = self.SelectedKey;
            if let Some(S) = Saved {
                self.Select(Selection::Historical(S.Id), C);
                Passed &= self.SelectedSeries == Some(S.Id);
            }
            if let Some(K) = Restore {
                self.Select(Selection::Series(K), C);
            }
            {
                let mut P = C.Plot.borrow_mut();
                P.Zoom(true);
                P.Pan(-0.1);
                P.Reset(1_800_000);
            }
            self.Command(COMMIT, C);
            self.Command(COMMIT, C);
            self.Command(RAM, C);
            self.Command(RAM, C);
            self.SmokePassed = Passed;
            unsafe {
                PostMessageW(self.Window, SMOKE_LIFECYCLE, 0, 0);
            }
        }
        if self.Started.elapsed().as_secs() >= self.SmokeDuration {
            unsafe {
                KillTimer(self.Window, 1);
                PostMessageW(self.Window, SMOKE_CAPTURE, 0, 0);
            }
        }
    }
}
unsafe fn FinishSmoke(Window: HWND, C: &WindowContext) {
    unsafe {
        let Capture = capture::CaptureWindow(Window, std::path::Path::new("artifacts/Smoke.bmp"));
        let mut Ui = C.Ui.borrow_mut();
        Ui.Refresh(C, true);
        let Count = C.Plot.borrow().Data.len();
        let Export = Ui.ExportCsv(C).is_ok();
        let Own = Ui
            .Snapshot
            .Processes
            .iter()
            .find(|P| P.Identity.Pid == std::process::id())
            .and_then(|P| P.Memory);
        let Stored = Ui
            .Shared
            .lock()
            .unwrap_or_else(|E| E.into_inner())
            .StoredSeries
            .len();
        let D = Ui
            .Shared
            .lock()
            .unwrap_or_else(|E| E.into_inner())
            .Diagnostics
            .clone();
        let Passed = Ui.SmokePassed
            && Ui.SmokeLifecyclePassed
            && Ui.SmokeWatched
            && Count >= 3
            && Export
            && Capture.is_ok()
            && Stored > 0;
        let Report = format!(
            "{{\"Passed\":{Passed},\"ThemeRepaintChecks\":{},\"DurationSeconds\":{},\"Samples\":{Count},\"Processes\":{},\"Applications\":{},\"StoredSeries\":{Stored},\"HistoryAllocatedBytes\":{},\"PrivateCommitBytes\":{},\"PrivateResidentBytes\":{},\"CollectionMs\":{},\"UiMs\":{},\"InteractiveChecks\":{},\"Export\":{Export},\"Capture\":{},\"PrivateCommitPeakBytes\":{},\"PrivateResidentPeakBytes\":{},\"AverageCpuOneCorePercent\":{:.4},\"PeakIntervalCpuOneCorePercent\":{:.4},\"GdiObjects\":{},\"UserObjects\":{},\"WriteBytes\":{},\"PeakSchedulingDelayMs\":{},\"DroppedPoints\":{}}}",
            Ui.SmokeThemePassed,
            Ui.Started.elapsed().as_secs(),
            Ui.Snapshot.Processes.len(),
            Ui.Snapshot.Applications.len(),
            Ui.HistoryBytes,
            Own.map_or(0, |M| M.PrivateBytes),
            Own.and_then(|M| M.PrivateResidentBytes).map_or(0, |V| V),
            Ui.CollectionMs,
            Ui.UiMs,
            Ui.SmokePassed,
            Capture.is_ok(),
            D.PrivateCommitPeak,
            D.PrivateResidentPeak,
            D.CpuAverage,
            D.CpuIntervalPeak,
            D.GdiObjects,
            D.UserObjects,
            D.WriteBytes,
            D.SchedulingDelayPeakMs,
            D.DroppedPoints
        );
        let _ = std::fs::create_dir_all("artifacts");
        if std::fs::write("artifacts/Smoke.json", Report).is_err() {
            Log("[TaskLens:Checks] Unable to write smoke report");
        }
        drop(Ui);
        DestroyWindow(Window);
    }
}

pub fn Run() -> Result<(), String> {
    unsafe {
        let Smoke = std::env::args().any(|A| A == "--smoke-test");
        let Desktop = if Smoke {
            Some(capture::TestDesktop::Open()?)
        } else {
            None
        };
        let Quiet = std::env::args().any(|A| A == "--autostart" || A == "--background");
        let InstanceGuard = if Smoke {
            None
        } else {
            match crate::lifecycle::Instance::Open()? {
                Some(I) => Some(I),
                None => {
                    if !Quiet {
                        crate::lifecycle::ShowExisting();
                    }
                    return Ok(());
                }
            }
        };
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let Context = Box::new(WindowContext::New(Smoke));
        let Instance = GetModuleHandleW(null());
        for (Name, Proc) in [
            (
                "TaskLensMonitor",
                Some(WindowProc as unsafe extern "system" fn(HWND, u32, usize, isize) -> isize),
            ),
            (
                "TaskLensMemoryChart",
                Some(ChartProc as unsafe extern "system" fn(HWND, u32, usize, isize) -> isize),
            ),
            (
                "TaskLensInspector",
                Some(
                    inspector::Proc as unsafe extern "system" fn(HWND, u32, usize, isize) -> isize,
                ),
            ),
        ] {
            let ClassName = Wide(Name);
            let Class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Proc,
                hInstance: Instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: ClassName.as_ptr(),
                ..zeroed()
            };
            if RegisterClassW(&Class) == 0 {
                return Err(format!("Cannot register {Name}"));
            }
        }
        let Window = CreateWindowExW(
            0,
            Wide("TaskLensMonitor").as_ptr(),
            Wide("TaskLens Monitor").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1040,
            920,
            null_mut(),
            null_mut(),
            Instance,
            (&*Context as *const WindowContext).cast(),
        );
        if Window.is_null() {
            return Err("Cannot create native window".into());
        }
        {
            let mut Ui = Context.Ui.borrow_mut();
            Ui.Window = Window;
            if let Err(E) = Ui.Create(&Context) {
                drop(Ui);
                DestroyWindow(Window);
                return Err(E);
            }
        }
        Context
            .TaskbarCreated
            .set(RegisterWindowMessageW(Wide("TaskbarCreated").as_ptr()));
        let Background = {
            let mut Ui = Context.Ui.borrow_mut();
            if !Smoke
                && (Ui.Preferences.Background || std::env::args().any(|A| A == "--background"))
            {
                Ui.TrayAvailable = tray::Set(Window, true);
            }
            Ui.TrayAvailable
        };
        // Smoke windows are visible only on the isolated, non-input test desktop.
        if !Quiet || Smoke {
            ShowWindow(Window, SW_SHOWNORMAL);
            UpdateWindow(Window);
        } else if !Background {
            ShowWindow(Window, SW_SHOWMINNOACTIVE);
        }
        match Collector::Start() {
            Ok(Collector) => {
                Collector.NotifyWindow(Window);
                Collector.Wake();
                let mut Ui = Context.Ui.borrow_mut();
                Ui.Shared = Arc::clone(&Collector.State);
                Ui.Collector = Some(Collector);
            }
            Err(E) => Context.Ui.borrow_mut().Status = format!("Collection unavailable: {E}"),
        }
        if !Smoke {
            let Client = crate::updates::Client::New(Window);
            Client.Start(Context.Ui.borrow().Preferences.Updates);
            Context.Ui.borrow_mut().Updater = Some(Client);
        }
        if Smoke {
            SetTimer(Window, 1, 500, None);
        }
        let mut Message: MSG = zeroed();
        let mut Error = None;
        loop {
            let Result = GetMessageW(&mut Message, null_mut(), 0, 0);
            if Result <= 0 {
                if Result < 0 {
                    Error = Some("Native message loop failed".to_string());
                } else if Message.wParam != 0 {
                    Error = Some("Native callback failed".to_string());
                }
                break;
            }
            if Message.message == WM_KEYDOWN && Message.wParam == 0x46 && GetKeyState(0x11) < 0 {
                SetFocus(Context.Ui.borrow().Search);
                continue;
            }
            if IsDialogMessageW(Window, &Message) == 0 {
                TranslateMessage(&Message);
                DispatchMessageW(&Message);
            }
        }
        let (Collector, Inspector, Icons) = {
            let mut Ui = Context.Ui.borrow_mut();
            (Ui.Collector.take(), Ui.Inspector, Ui.Icons)
        };
        drop(Collector);
        if IsWindow(Inspector) != 0 {
            DestroyWindow(Inspector);
        }
        if IsWindow(Window) != 0 {
            DestroyWindow(Window);
        }
        if Icons != 0 {
            ImageList_Destroy(Icons);
        }
        for Font in [Context.Font.get(), Context.Bold.get(), Context.Large.get()] {
            if !Font.is_null() {
                DeleteObject(Font);
            }
        }
        for Brush in [Context.BackgroundBrush.get(), Context.SurfaceBrush.get()] {
            if !Brush.is_null() {
                DeleteObject(Brush);
            }
        }
        drop(Desktop);
        drop(InstanceGuard);
        Error.map_or(Ok(()), Err)
    }
}
