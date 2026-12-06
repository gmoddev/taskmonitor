use super::*;

pub(super) unsafe extern "system" fn Proc(Window: HWND, Message: u32, W: usize, L: isize) -> isize {
    unsafe {
        if Message == WM_NCCREATE {
            let C = &*(L as *const CREATESTRUCTW);
            SetWindowLongPtrW(Window, GWLP_USERDATA, C.lpCreateParams as isize);
        }
        let Context = ContextOf(Window);
        match Message {
            WM_CREATE => {
                if let Some(C) = Context {
                    let Edit = CreateWindowExW(
                        0,
                        Wide("EDIT").as_ptr(),
                        null(),
                        WS_CHILD
                            | WS_VISIBLE
                            | WS_TABSTOP
                            | WS_VSCROLL
                            | ES_MULTILINE as u32
                            | ES_READONLY as u32
                            | ES_AUTOVSCROLL as u32,
                        14,
                        14,
                        600,
                        600,
                        Window,
                        1usize as HMENU,
                        GetModuleHandleW(null()),
                        null(),
                    );
                    SendMessageW(Edit, WM_SETFONT, C.Font.get() as usize, 0);
                }
                0
            }
            WM_SIZE => {
                let mut R: RECT = zeroed();
                GetClientRect(Window, &mut R);
                MoveWindow(
                    GetDlgItem(Window, 1),
                    16,
                    12,
                    (R.right - 32).max(1),
                    (R.bottom - 24).max(1),
                    1,
                );
                0
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                if let Some(C) = Context {
                    SetTextColor(W as HDC, C.Palette.get().Text);
                    SetBkColor(W as HDC, C.Palette.get().Background);
                    C.BackgroundBrush.get() as isize
                } else {
                    0
                }
            }
            WM_ERASEBKGND => {
                if let Some(C) = Context {
                    let mut R: RECT = zeroed();
                    GetClientRect(Window, &mut R);
                    Fill(W as HDC, &R, C.Palette.get().Background);
                }
                1
            }
            WM_CLOSE => {
                DestroyWindow(Window);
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

pub(super) fn Open(Parent: HWND, Existing: HWND, Context: &WindowContext) -> HWND {
    unsafe {
        if !Existing.is_null() && IsWindow(Existing) != 0 {
            if IsWindowVisible(Parent) != 0 {
                ShowWindow(Existing, SW_SHOWNORMAL);
            }
            return Existing;
        }
        let Window = CreateWindowExW(
            0,
            Wide("TaskLensInspector").as_ptr(),
            Wide("TaskLens · Process evidence").as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            760,
            720,
            Parent,
            null_mut(),
            GetModuleHandleW(null()),
            Context as *const WindowContext as *const _,
        );
        ApplyTheme(Window, Context);
        if IsWindowVisible(Parent) != 0 {
            ShowWindow(Window, SW_SHOWNORMAL);
        }
        Window
    }
}

pub(super) fn ApplyTheme(Window: HWND, Context: &WindowContext) {
    unsafe {
        if Window.is_null() || IsWindow(Window) == 0 {
            return;
        }
        let P = Context.Palette.get();
        for Attribute in [DWMWA_CAPTION_COLOR, DWMWA_BORDER_COLOR] {
            DwmSetWindowAttribute(
                Window,
                Attribute as u32,
                (&P.Background as *const u32).cast(),
                4,
            );
        }
        DwmSetWindowAttribute(
            Window,
            DWMWA_TEXT_COLOR as u32,
            (&P.Text as *const u32).cast(),
            4,
        );
        let Dark = P.Dark as i32;
        DwmSetWindowAttribute(
            Window,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&Dark as *const i32).cast(),
            4,
        );
        theme::Invalidate(Window);
    }
}

pub(super) fn Update(Window: HWND, Ui: &UiState) {
    unsafe {
        if Window.is_null() || IsWindow(Window) == 0 {
            return;
        }
        let Some(Key) = Ui.SelectedKey else {
            SetWindowTextW(GetDlgItem(Window, 1), Wide(&Ui.Evidence).as_ptr());
            return;
        };
        let P = Ui
            .Snapshot
            .Processes
            .iter()
            .find(|P| Ui.SelectedSeries.is_none() && P.Identity == Key.Identity);
        let Details = Ui
            .Details
            .as_ref()
            .filter(|D| Ui.SelectedSeries.is_none() && D.Identity == Key.Identity);
        let Started = if Key.Identity.CreationTime > 116_444_736_000_000_000 {
            Timestamp((Key.Identity.CreationTime - 116_444_736_000_000_000) / 10_000)
        } else {
            "Unavailable".into()
        };
        let Parent = P
            .and_then(|P| P.Parent)
            .map(|Id| {
                format!(
                    "PID {} · creation {} (validated identity)",
                    Id.Pid, Id.CreationTime
                )
            })
            .unwrap_or_else(|| "No validated parent in this recording".into());
        let Children = Ui
            .Snapshot
            .Processes
            .iter()
            .filter(|P| P.Parent == Some(Key.Identity))
            .map(|P| format!("{} (PID {})", P.Name, P.Identity.Pid))
            .collect::<Vec<_>>()
            .join(", ");
        let Image = Details
            .map(|D| &D.Image)
            .or_else(|| Ui.Images.get(&Ui.SelectedPath.to_lowercase()));
        let Company = Image
            .map(|I| I.Company.as_str())
            .filter(|S| !S.is_empty())
            .unwrap_or("Unavailable");
        let Version = Image
            .map(|I| I.Version.as_str())
            .filter(|S| !S.is_empty())
            .unwrap_or("Unavailable");
        let Command = Details
            .map(|D| D.CommandLine.as_str())
            .filter(|S| !S.is_empty())
            .unwrap_or("Unavailable; not retained in history");
        let Coverage = Details
            .map(|D| D.Status.as_str())
            .unwrap_or("Inspection pending or unavailable");
        let Handles = P
            .and_then(|P| P.Memory)
            .and_then(|M| M.Handles)
            .map(|N| N.to_string())
            .unwrap_or_else(|| "Unavailable".into());
        let Threads = P
            .map(|P| P.Threads.to_string())
            .unwrap_or_else(|| "Unavailable".into());
        let Group = Ui
            .Snapshot
            .Applications
            .iter()
            .find(|A| Ui.SelectedSeries.is_none() && A.Identity == Key.Identity);
        let Membership = Group
            .map(|A| {
                format!(
                    "{} members; anchor {}",
                    A.Members.len(),
                    if A.AnchorObserved {
                        "currently observed"
                    } else {
                        "historical; surviving members retain ownership"
                    }
                )
            })
            .unwrap_or_else(|| "Individual process".into());
        let Startup = {
            let S = Ui.Shared.lock().unwrap_or_else(|E| E.into_inner());
            S.StartupEntries
                .iter()
                .filter(|E| {
                    !Ui.SelectedPath.is_empty()
                        && E.Target
                            .to_lowercase()
                            .contains(&Ui.SelectedPath.to_lowercase())
                })
                .map(|E| format!("{} — {}", E.Name, E.Source))
                .take(16)
                .collect::<Vec<_>>()
                .join("\r\n")
        };
        let Content = format!(
            "{}\r\n\r\nIDENTITY\r\nPID {} · creation {}\r\nStarted {}\r\n{}\r\n\r\nEXECUTABLE\r\n{}\r\n\r\nCOMMAND LINE (current validated process only)\r\n{}\r\n\r\nON-DISK METADATA\r\nCompany: {}\r\nVersion: {}\r\nPublisher signature: not verified. Company text is unverified file metadata.\r\n\r\nRELATIONSHIPS\r\nParent: {}\r\nChildren: {}\r\nHandles: {}    Threads: {}\r\n\r\nPOSSIBLE STARTUP ASSOCIATION (text match; not writer attribution)\r\n{}\r\n\r\nEVIDENCE / COVERAGE\r\n{}\r\n{}\r\n\r\nMONITOR DIAGNOSTICS\r\nCollection {} ms · UI projection {} ms\r\nIn-memory history allocation estimate {} · {} raw points\r\n{}\r\n\r\nRead-only. No injection, suspension, memory trimming, driver, service, or network requests.",
            Ui.SelectedName,
            Key.Identity.Pid,
            Key.Identity.CreationTime,
            Started,
            Membership,
            Ui.SelectedPath,
            Command,
            Company,
            Version,
            Parent,
            if Children.is_empty() {
                "None currently observed"
            } else {
                &Children
            },
            Handles,
            Threads,
            if Startup.is_empty() {
                "No matching observed entry; shortcuts may hide their target"
            } else {
                &Startup
            },
            Ui.Evidence,
            Coverage,
            Ui.CollectionMs,
            Ui.UiMs,
            FormatBytes(Ui.HistoryBytes as u64),
            Ui.HistoryPoints,
            Ui.HistoryStatus
        );
        SetWindowTextW(GetDlgItem(Window, 1), Wide(&Content).as_ptr());
        let D = Ui
            .Shared
            .lock()
            .unwrap_or_else(|E| E.into_inner())
            .Diagnostics
            .clone();
        let Extra = format!(
            "\r\n\r\nSELF-MEASUREMENT\r\nSampled peak commit {} · sampled peak private RAM {}\r\nAverage CPU {:.3}% · peak interval CPU {:.3}% (one logical CPU)\r\nGDI objects {} · USER objects {}\r\nProcess I/O write bytes {} (includes all file writes; not physical disk bytes)\r\nPeak scheduling delay {} ms · retired/dropped history points {}\r\nOS memory, GDI, USER and I/O queries can be unavailable on unsupported systems; peaks are sampled, not lifetime OS maxima.",
            FormatBytes(D.PrivateCommitPeak),
            FormatBytes(D.PrivateResidentPeak),
            D.CpuAverage,
            D.CpuIntervalPeak,
            D.GdiObjects,
            D.UserObjects,
            FormatBytes(D.WriteBytes),
            D.SchedulingDelayPeakMs,
            D.DroppedPoints
        );
        let Content = Content + &Extra;
        SetWindowTextW(GetDlgItem(Window, 1), Wide(&Content).as_ptr());
    }
}
