# Using TaskLens Monitor

A small native Windows process and memory-history monitor in Rust. Inspired by
[TaskLens](https://github.com/gmoddev/TaskLens), with one collector thread,
virtualized Win32 controls, and no browser runtime. Runtime dependencies are
Windows system DLLs. Rust dependencies are the Win32 bindings and `serde_json` with
their small supporting crates; there is no GUI or HTTP framework runtime.

## Run

Run `TaskLensSetup-<version>.exe` for per-user installation, or use the portable
`TaskLensMonitor.exe`. Administrator privileges are not required. The target is
x64 Windows 11 / MSVC. Setup asks three independent questions, all off by default:
run in the background, receive updates, and auto-start.

The installer copies the same compact application into
`%LOCALAPPDATA%\Programs\TaskLensMonitor`, adds a Start menu shortcut and Windows
Apps uninstall entry, and saves the chosen preferences. Install does not launch
the monitor until Open TaskLens is clicked. Settings in the app or tray can change
the choices later. Uninstall keeps saved history and preferences.

```powershell
cargo build --locked --release -j 1
.\target\release\tasklens-monitor.exe
```

Ordinary process monitoring is read-only. Sign-in registration is written only
when auto-start is explicitly saved in setup/settings. There is no service,
driver, injection, memory trimming, process suspension, or elevation. With
background enabled, closing the main window hides it to the tray and collection
continues; Quit in the tray stops it and flushes pending history. Otherwise closing
the window stops collection. Sign-in launch is quiet: tray when background is
enabled, otherwise minimized without activation. Errors use status text and a
bounded log, without error dialogs or consoles.

Updates are opt-in and use one GitHub release check at startup. The Update button
appears only for a supported newer release. Clicking it downloads, verifies,
replaces, and restarts the app. Offline/denied checks are skipped quietly; there
are no periodic checks. See [release details](Releases.md) for bounds and assets.

## Investigate

- **Applications:** inferred groups with friendly executable names and icons.
  Click the disclosure arrow or double-click a group to inspect its processes.
  Grouping uses validated ancestry and retained observations, never executable
  names alone. Separate window owners and known Windows launchers form boundaries.
  Hiding a window does not discard membership. Surviving helpers retain a former
  anchor when it exits. These relationships are evidence, not proof of ownership.
- **Processes:** individual process identities and their counters. Click a column
  header to sort numerically; search by name, path, or PID. Ctrl+F focuses search.
- **Inspect:** a selectable, scrolling native evidence window shows identity,
  path, command line when available, on-disk company/version, parent/children,
  handles, threads, possible startup associations, and coverage. Company text is
  **unverified metadata**, not a verified publisher signature. Command lines are
  queried only on demand with identity validation and are not saved to disk.
- **Timeline:** observations for the selected process/application. The graph has
  independent commit/RAM switches, 5m–7d ranges, wheel zoom, middle-drag pan,
  drag-to-select an interval, hover values, and event markers. Keyboard arrows
  pan, +/- zoom, and Home returns to the latest data. Min/max whiskers preserve
  peaks inside persisted buckets. Drag the divider above the detail card to resize.
- **Watch:** sample this identity at roughly one second. Discovery still occurs
  every five seconds. Up to 16 watches are allowed; a watch does not transfer to a
  reused PID. **Pin** saves an application path and watches independently observed
  launches of that path in later recordings. Unpin removes that selected watch.
- **Startup:** Run/RunOnce, both machine registry views, the shared user registry
  view counted once, and local user/common Startup folders. Existing entries form
  a baseline. Registry/folder notifications plus 30-second reconciliation detect
  later changes. Shortcuts are not executed or resolved. Writer attribution is
  unavailable. Notification failures trigger watcher repair.
- **Findings:** rising private-memory baselines, membership additions, newly
  observed startup entries, and processes surviving their former anchor. Findings
  are investigation prompts with supporting observations, never automatic actions.
- **History:** discover saved process/application recordings, including exited
  processes. Select a record or explicitly choose a recording from the graph's
  session selector. Current and previous recordings are never silently blended.
- **Diagnostics:** sampled memory peaks, CPU average and interval peak, GDI/USER
  counts, file-write bytes, scheduling delay, history capacity, retired points,
  and collection/projection durations. CPU percentages refer to one logical CPU.
- **Theme:** cycle system, dark, and light. Windows high contrast takes precedence.
  Theme changes repaint every child control and any open inspector immediately,
  without requiring a click or resize.
  **Export** saves selected timeline samples and bucket extrema as CSV under
  `%LOCALAPPDATA%\TaskLensMonitor\Exports`; the status area shows its path.
  CSV exports include endpoint completeness, a composition fingerprint, and
  separate flags for membership changes, unavailable samples inside a saved
  bucket, and legacy coverage uncertainty.

Private commit includes private backing that may be paged out. Private RAM is the
resident private working set. Do not add these two metrics together. `Unavailable`
means unsupported, inaccessible, or a failed query. `≥` is a partial lower bound.
An incomplete CSV row is not a valid measurement. Graph lines break at missing
observations, long gaps, and membership changes instead of interpolating them.

The detail card separates total application change from continuing-process growth,
new-member memory, and departed-member memory. The total slope can span membership
changes (marked `*`); it does not establish continuing-process growth. A sustained
baseline finding requires complete, continuous observations, at least 15 minutes,
material growth, and rising floors in three five-minute windows. Minute summaries
allow this analysis during ordinary monitoring despite short raw retention.
Caching, workload changes, and expected background work can produce these patterns.

## Storage and bounds

All data stays under `%LOCALAPPDATA%\TaskLensMonitor`: `History.sqlite` and its WAL,
`Pins.txt`, exports, and two diagnostic logs capped at approximately 1 MiB each.
Paths, process names, identities, memory counters, and event text are persisted.
There is no cloud synchronization. Collection continues while hidden to the tray
and stops when the process exits. Preferences are stored in `Preferences.ini`;
update staging and a transient helper use the `Maintenance` subdirectory.

- Normal raw history: 120 points per identity. Watched raw history: up to 3,600.
  A group watch still samples each member at one second, but only explicitly
  watched application/process rows receive the long raw buffer. Helpers use the
  normal raw limit and saved history for older observations, avoiding a separate
  hour-long ring for every short-lived helper.
  Minute floors retain up to 60 summaries independently of raw retention.
- Global raw bounds: 120,000 points / 4,096 series and a 10 MiB estimated allocation
  budget. The estimate uses actual deque capacities and estimated map overhead;
  it is not a process-wide memory limit. Budget pressure trims older ordinary
  points before watched points, preserving active traces where possible. New
  series may be refused under pressure. After a successful flush and complete
  inventory, departed series already durable on disk are released from RAM.
  Unflushed departed traces retain the one-hour fallback. Selected live timelines
  refresh their disk portion every 30 seconds without network traffic.
- Disk samples: 15-second buckets, compacted to 1 minute after 1h and 5 minutes
  after 24h. Minimum/maximum commit, membership changes, and unavailable samples
  survive compaction as separate metadata. Valid endpoints stay measurable even
  when another observation in their bucket was unavailable. Old recordings did
  not distinguish missing data from membership changes; those buckets remain
  labeled uncertain rather than being retroactively repaired.
  Writes normally batch every minute and on clean close. A crash may lose pending
  data. Retention targets seven days, subject to bounded maintenance and pressure.
- SQLite uses the Windows `winsqlite3.dll`, loaded from System32, with a 1 MiB page
  cache, no memory mapping, a 128 MiB database page cap, and oldest-sample retirement
  beginning near 112 MiB. WAL and transient filesystem overhead are additional.
  Storage errors preserve live monitoring and appear in status.
- UI history reads cap at 4,096 points; session choices at 64 per path; historical
  discovery at 512 recent series. The list prioritizes application records at
  equal timestamps. A query is not a complete forensic archive.
- Startup: 512 entries / 512 KiB text; 256 startup changes / 256 KiB change text.
  General events: 512 in memory, 10,000 on disk with bounded expiry. Image metadata
  and icons: 128 paths. The cached graph bitmap is capped at 4 MiB.

## Validate and current limits

```powershell
python tools/Check.py
```

Checks use one compiler job and a separate `target/verify` incremental directory
so a running development build stays untouched. They run Debug/Release tests,
build a release, exercise the real UI on an **isolated, non-input desktop**, export CSV, render a screenshot,
and package the result. A running packaged EXE is preserved using a versioned
output name. Test data is isolated under `artifacts/SmokeState-<pid>`.

Tests cover PID reuse, stable groups, counter attribution, gaps, missing samples,
growth/sawtooth patterns, capacity pressure, synthetic seven-day timestamps,
database reopening, aggregation extrema, expiry, and recording separation.
Hidden UI checks cover search, numeric sorting, all tabs, themes, inspection,
watch sampling, graph controls, repeated resizing, rendering, and clean shutdown.
Theme checks verify pending repaint regions for every control before any click
or screenshot can force a repaint. The isolated desktop is never switched into view.
`artifacts/Smoke.json` reports measured short-run overhead, not a long-run guarantee.

Protected/higher-integrity processes may be unreadable. Discovery can miss very
short-lived processes; sleep/resume creates gaps. No ETW/boot capture, optional
elevated helper, scheduled-task/service startup coverage, signature verification,
allocation stacks, networking analysis, side-by-side session comparison,
or external-tool integration is implemented. Column widths are adjustable through
the native header; configurable column sets and saved layouts remain pending.
Live 24h/7d soak tests and physical DPI, accessibility, and high-contrast checks
remain pending. The audit's performance budgets are targets, not certified limits.
