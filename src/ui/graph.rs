use super::theme::{Fill, Palette, Text};
use crate::events::ObservationEvent;
use crate::history::Sample;
use crate::model::FormatBytes;
use std::mem::zeroed;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone)]
pub struct Point {
    pub Sample: Sample,
    pub Minimum: u64,
    pub Maximum: u64,
    pub GapMs: u64,
    pub Flags: u8,
}
impl Point {
    fn Description(&self, Previous: Option<&Self>) -> String {
        use crate::storage::{BUCKET_INCOMPLETE, BUCKET_MEMBERSHIP, LEGACY_INCOMPLETE};
        if self.Flags & LEGACY_INCOMPLETE != 0 {
            return "Older saved bucket · missing coverage or membership change; the old recorder did not distinguish these.".into();
        }
        if !self.Sample.Complete {
            return "Incomplete observation · one or more counters or inventory entries unavailable; no value interpolated.".into();
        }
        let Note = if self.Flags & BUCKET_INCOMPLETE != 0 {
            " · saved interval contains unavailable observations"
        } else if self.Flags & BUCKET_MEMBERSHIP != 0
            || Previous.is_some_and(|P| P.Sample.Composition != self.Sample.Composition)
        {
            " · membership changed; endpoint measured"
        } else {
            ""
        };
        format!(
            "{} · commit {} · RAM {} · {} processes{}",
            super::Timestamp(self.Sample.UnixMs),
            FormatBytes(self.Sample.PrivateBytes),
            self.Sample
                .ResidentBytes
                .map(FormatBytes)
                .unwrap_or_else(|| "unavailable".into()),
            self.Sample.ProcessCount,
            Note
        )
    }
}
pub struct Plot {
    pub Data: Vec<Point>,
    pub Events: Vec<ObservationEvent>,
    pub RangeMs: u64,
    pub End: Option<u64>,
    pub Commit: bool,
    pub Ram: bool,
    pub Hover: Option<i32>,
    pub Drag: Option<(i32, u64, u64)>,
    pub Selection: Option<i32>,
    pub Width: i32,
    pub Height: i32,
    pub Dc: HDC,
    pub Bitmap: HBITMAP,
    Old: HGDIOBJ,
}
impl Default for Plot {
    fn default() -> Self {
        Self {
            Data: Vec::new(),
            Events: Vec::new(),
            RangeMs: 1_800_000,
            End: None,
            Commit: true,
            Ram: true,
            Hover: None,
            Drag: None,
            Selection: None,
            Width: 0,
            Height: 0,
            Dc: null_mut(),
            Bitmap: null_mut(),
            Old: null_mut(),
        }
    }
}
impl Drop for Plot {
    fn drop(&mut self) {
        self.Release();
    }
}
impl Plot {
    pub(super) fn Release(&mut self) {
        unsafe {
            if !self.Dc.is_null() {
                SelectObject(self.Dc, self.Old);
            }
            if !self.Bitmap.is_null() {
                DeleteObject(self.Bitmap);
            }
            if !self.Dc.is_null() {
                DeleteDC(self.Dc);
            }
            self.Dc = null_mut();
            self.Bitmap = null_mut();
            self.Width = 0;
            self.Height = 0;
        }
    }
    pub fn Window(&self) -> (u64, u64) {
        let Latest = self.Data.last().map_or(0, |P| P.Sample.UnixMs);
        let End = self.End.unwrap_or(Latest);
        let First = self.Data.first().map_or(End, |P| P.Sample.UnixMs);
        (
            End.saturating_sub(self.RangeMs).max(First),
            End.max(First + 1000),
        )
    }
    pub fn Reset(&mut self, Range: u64) {
        self.RangeMs = Range;
        self.End = None;
    }
    pub fn Zoom(&mut self, In: bool) {
        self.RangeMs = if In {
            self.RangeMs * 4 / 5
        } else {
            self.RangeMs * 5 / 4
        }
        .clamp(30_000, 7 * 86_400_000);
    }
    pub fn Pan(&mut self, Fraction: f64) {
        let (_, End) = self.Window();
        self.End = Some((End as f64 + Fraction * self.RangeMs as f64).max(0.0) as u64);
    }
    pub fn TimeAt(&self, X: i32, Width: i32, Scale: f64) -> u64 {
        let (Start, End) = self.Window();
        let Left = (76.0 * Scale) as i32;
        let Right = Width - (16.0 * Scale) as i32;
        Start
            + ((X - Left).clamp(0, (Right - Left).max(1)) as f64 / (Right - Left).max(1) as f64
                * (End - Start) as f64) as u64
    }
    pub unsafe fn Draw(&mut self, Window: HWND, Target: HDC, Palette: Palette, Font: HFONT) {
        unsafe {
            let mut Bounds: RECT = zeroed();
            GetClientRect(Window, &mut Bounds);
            if Bounds.right <= 0 || Bounds.bottom <= 0 || Target.is_null() {
                return;
            }
            let CacheAllowed = Bounds.right as u64 * Bounds.bottom as u64 * 4 <= 4 * 1024 * 1024;
            if self.Width != Bounds.right || self.Height != Bounds.bottom {
                self.Release();
            }
            if CacheAllowed && self.Dc.is_null() {
                self.Dc = CreateCompatibleDC(Target);
                self.Bitmap = CreateCompatibleBitmap(Target, Bounds.right, Bounds.bottom);
                if !self.Dc.is_null() && !self.Bitmap.is_null() {
                    self.Old = SelectObject(self.Dc, self.Bitmap);
                    self.Width = Bounds.right;
                    self.Height = Bounds.bottom;
                }
            }
            let Dc = if self.Dc.is_null() || self.Bitmap.is_null() {
                Target
            } else {
                self.Dc
            };
            Fill(Dc, &Bounds, Palette.Surface);
            let Scale =
                windows_sys::Win32::UI::HiDpi::GetDpiForWindow(Window).max(96) as f64 / 96.0;
            let S = |X: i32| (X as f64 * Scale) as i32;
            let Area = RECT {
                left: S(76),
                top: S(18),
                right: Bounds.right - S(16),
                bottom: Bounds.bottom - S(40),
            };
            let (Start, End) = self.Window();
            let Visible: Vec<_> = self
                .Data
                .iter()
                .filter(|P| P.Sample.UnixMs >= Start && P.Sample.UnixMs <= End && P.Sample.Complete)
                .collect();
            let mut Minimum = u64::MAX;
            let mut Maximum = 0;
            for P in &Visible {
                if self.Commit {
                    Minimum = Minimum.min(P.Minimum);
                    Maximum = Maximum.max(P.Maximum);
                }
                if self.Ram
                    && let Some(Ram) = P.Sample.ResidentBytes
                {
                    Minimum = Minimum.min(Ram);
                    Maximum = Maximum.max(Ram);
                }
            }
            if Minimum == u64::MAX || !self.Commit && !self.Ram {
                Text(
                    Dc,
                    Font,
                    Palette.Muted,
                    "Select an application or historical session to investigate its memory.",
                    Area,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            } else {
                let Padding = ((Maximum - Minimum) as f64 * 0.12).max(1024.0 * 1024.0);
                let Low = (Minimum as f64 - Padding).max(0.0);
                let High = Maximum as f64 + Padding;
                let X = |Time: u64| {
                    Area.left
                        + ((Time.saturating_sub(Start)) as f64 / (End - Start).max(1) as f64
                            * (Area.right - Area.left) as f64) as i32
                };
                let Y = |Value: u64| {
                    Area.bottom
                        - ((Value as f64 - Low) / (High - Low).max(1.0)
                            * (Area.bottom - Area.top) as f64) as i32
                };
                let Grid = CreatePen(PS_DOT, 1, Palette.Border);
                let Previous = SelectObject(Dc, Grid);
                for Tick in 0..=3 {
                    let Value = Low + (High - Low) * Tick as f64 / 3.0;
                    let At = Y(Value as u64);
                    MoveToEx(Dc, Area.left, At, null_mut());
                    LineTo(Dc, Area.right, At);
                    Text(
                        Dc,
                        Font,
                        Palette.Muted,
                        &FormatBytes(Value as u64),
                        RECT {
                            left: 0,
                            top: At - S(9),
                            right: Area.left - S(10),
                            bottom: At + S(10),
                        },
                        DT_RIGHT | DT_SINGLELINE,
                    );
                }
                SelectObject(Dc, Previous);
                DeleteObject(Grid);
                IntersectClipRect(
                    Dc,
                    Area.left,
                    Area.top - S(4),
                    Area.right + 1,
                    Area.bottom + 1,
                );
                for Resident in [false, true] {
                    if Resident && !self.Ram || !Resident && !self.Commit {
                        continue;
                    }
                    let Pen = CreatePen(
                        if Resident { PS_DASH } else { PS_SOLID },
                        S(2).max(1),
                        if Resident {
                            Palette.Green
                        } else {
                            Palette.Accent
                        },
                    );
                    let Old = SelectObject(Dc, Pen);
                    let mut Segment: Vec<POINT> = Vec::new();
                    let mut Previous: Option<&Point> = None;
                    for P in &self.Data {
                        let Value = if Resident {
                            P.Sample.ResidentBytes
                        } else {
                            Some(P.Sample.PrivateBytes)
                        };
                        let Broken = !P.Sample.Complete
                            || Value.is_none()
                            || P.Flags != 0
                            || Previous.is_some_and(|Q| {
                                P.Sample.UnixMs.saturating_sub(Q.Sample.UnixMs)
                                    > P.GapMs.max(Q.GapMs)
                                    || P.Sample.Composition != Q.Sample.Composition
                                    || !Q.Sample.Complete
                                    || Q.Flags != 0
                            });
                        if Broken {
                            DrawSegment(
                                Dc,
                                &Segment,
                                if Resident {
                                    Palette.Green
                                } else {
                                    Palette.Accent
                                },
                            );
                            Segment.clear();
                        }
                        if P.Sample.Complete
                            && let Some(Value) = Value
                        {
                            Segment.push(POINT {
                                x: X(P.Sample.UnixMs),
                                y: Y(Value),
                            });
                        }
                        Previous = Some(P);
                    }
                    DrawSegment(
                        Dc,
                        &Segment,
                        if Resident {
                            Palette.Green
                        } else {
                            Palette.Accent
                        },
                    );
                    SelectObject(Dc, Old);
                    DeleteObject(Pen);
                }
                let Mark = CreatePen(PS_DOT, 1, Palette.Warning);
                let Old = SelectObject(Dc, Mark);
                for E in self
                    .Events
                    .iter()
                    .filter(|E| E.UnixMs >= Start && E.UnixMs <= End)
                    .take(100)
                {
                    let At = X(E.UnixMs);
                    MoveToEx(Dc, At, Area.top, null_mut());
                    LineTo(Dc, At, Area.bottom);
                }
                SelectObject(Dc, Old);
                DeleteObject(Mark);
                if self.Commit {
                    let Pen = CreatePen(PS_SOLID, 1, Palette.Muted);
                    let Old = SelectObject(Dc, Pen);
                    for P in Visible.iter().filter(|P| P.Maximum > P.Minimum).take(2048) {
                        let At = X(P.Sample.UnixMs);
                        MoveToEx(Dc, At, Y(P.Minimum), null_mut());
                        LineTo(Dc, At, Y(P.Maximum));
                    }
                    SelectObject(Dc, Old);
                    DeleteObject(Pen);
                }
                if let Some(Hover) = self.Hover {
                    let Time = self.TimeAt(Hover, Bounds.right, Scale);
                    let Right = self
                        .Data
                        .partition_point(|P| P.Sample.UnixMs < Time)
                        .min(self.Data.len().saturating_sub(1));
                    let Index = if Right > 0
                        && self.Data[Right - 1].Sample.UnixMs.abs_diff(Time)
                            < self.Data[Right].Sample.UnixMs.abs_diff(Time)
                    {
                        Right - 1
                    } else {
                        Right
                    };
                    if let Some(P) = self.Data.get(Index) {
                        let Pen = CreatePen(PS_DOT, 1, Palette.Muted);
                        let Old = SelectObject(Dc, Pen);
                        MoveToEx(Dc, Hover, Area.top, null_mut());
                        LineTo(Dc, Hover, Area.bottom);
                        SelectObject(Dc, Old);
                        DeleteObject(Pen);
                        SelectClipRgn(Dc, null_mut());
                        let Value =
                            P.Description(Index.checked_sub(1).and_then(|I| self.Data.get(I)));
                        Text(
                            Dc,
                            Font,
                            Palette.Text,
                            &Value,
                            RECT {
                                left: Area.left,
                                top: Bounds.bottom - S(22),
                                right: Bounds.right - S(8),
                                bottom: Bounds.bottom,
                            },
                            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );
                    }
                }
                SelectClipRgn(Dc, null_mut());
                let Span = format!(
                    "{} — {}   ·   min {} / max {}",
                    super::Timestamp(Start),
                    super::Timestamp(End),
                    FormatBytes(Minimum),
                    FormatBytes(Maximum)
                );
                if self.Hover.is_none() {
                    Text(
                        Dc,
                        Font,
                        Palette.Muted,
                        &Span,
                        RECT {
                            left: Area.left,
                            top: Bounds.bottom - S(24),
                            right: Bounds.right - S(8),
                            bottom: Bounds.bottom,
                        },
                        DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                }
            }
            if Dc != Target {
                BitBlt(Target, 0, 0, Bounds.right, Bounds.bottom, Dc, 0, 0, SRCCOPY);
            }
        }
    }
}
unsafe fn DrawSegment(Dc: HDC, Segment: &[POINT], Color: u32) {
    unsafe {
        if Segment.len() > 1 {
            Polyline(Dc, Segment.as_ptr(), Segment.len() as i32);
        } else if let Some(P) = Segment.first() {
            // Do not erase a valid observation just because adjacent membership or
            // coverage differs. A small point conveys measurement without a line.
            for (X, Y) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)] {
                SetPixelV(Dc, P.x + X, P.y + Y, Color);
            }
        }
    }
}

#[cfg(test)]
mod Tests {
    use super::*;
    #[test]
    fn HoverDoesNotCallMembershipChangesMissingAndPreservesLegacyUncertainty() {
        let mut P = Point {
            Sample: Sample {
                AtMs: 0,
                UnixMs: 0,
                PrivateBytes: 100,
                ResidentBytes: Some(50),
                ProcessCount: 2,
                Composition: 2,
                Complete: true,
            },
            Minimum: 100,
            Maximum: 100,
            GapMs: 15000,
            Flags: crate::storage::BUCKET_MEMBERSHIP,
        };
        let Text = P.Description(None);
        assert!(Text.contains("membership changed"));
        assert!(Text.contains("commit"));
        assert!(!Text.contains("Missing"));
        P.Flags = crate::storage::BUCKET_INCOMPLETE;
        assert!(
            P.Description(None)
                .contains("interval contains unavailable")
        );
        P.Sample.Complete = false;
        P.Flags = 0;
        assert!(P.Description(None).contains("Incomplete observation"));
        P.Flags = crate::storage::LEGACY_INCOMPLETE;
        assert!(
            P.Description(None)
                .contains("old recorder did not distinguish")
        );
    }
}
