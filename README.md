# TaskLens Monitor

This started as an experiment with Rust to see what all the hype was about. It
happened to fit the idea I was already working toward, so I kept going.

TaskLens is a simple, lightweight (actually lightweight), technical app similar to
Task Manager, with a very specific job: track what applications do to your memory
over time and help explain why the numbers changed.

An app using a few gigabytes tells you something. Knowing whether that came from
the same process slowly growing, another dozen helpers opening, or a bunch of
processes sticking around after their main window closed is a lot more useful.
That is what I wanted this to help with.

## What it does

- Groups related processes and lets you expand them to see the individual members.
- Tracks private commit and private RAM, with graphs and saved history.
- Separates growth in existing processes from memory added by new processes.
- Watches selected apps more closely and can remember them across launches.
- Notices changes to common Windows startup entries.
- Shows process details, observations worth investigating, and its own overhead.
- Offers a small per-user installer, optional tray monitoring, quiet sign-in
  launch, and an opt-in update button backed by GitHub releases.

It is still an experiment. A rising graph is a reason to investigate an app; it
does not automatically mean the app has a memory leak.

## Nerd stats

These are measured numbers from the 0.3.0 release build on Windows 11 x64. The
memory figures come from a short automated UI run, including theme changes,
opening the inspector and installer, and repeated resizing. Update checks were
disabled for this run.

| What | Measured |
| --- | --- |
| Application / standalone installer | 1.01 MiB each, using the same executable |
| Private RAM at the end of the run | 5.9 MiB |
| Private commit at the end of the run | 7.5 MiB |
| Processes listed | 493 |
| Collection / UI projection at the last sample | 1 ms / 2 ms |
| Current Rust dependencies | Win32 bindings and `serde_json` for release metadata |
| Normal runtime child processes | 0 |

Those memory numbers are from a 20-second test, not a promise that every machine
or a week of history will use exactly that amount. Longer sessions use more RAM
as history fills its configured limits. The app has a Diagnostics tab
because I want the overhead to stay visible. I am not claiming an idle CPU result
from a test that spends its time resizing windows.

## The compromises

Getting it this small meant making some compromises. For this app, I think they
were worth it.

The UI is native Win32 and GDI. That keeps the runtime small, but it also means
fairly plain controls and more work getting themes and redraws right. There is no
browser engine or separate renderer process sitting behind the window.

Normal discovery runs about every five seconds. Watched apps get roughly
one-second memory samples. That keeps background work down, but a process that
starts and exits between discovery passes can be missed.

History is bounded and older data is aggregated. Bucket minimums and maximums are
kept so short peaks can still show up, but it is not an unlimited recording of
every second. Missing counters and changes in process membership are tracked
separately; neither gets turned into a made-up smooth line.

Watching an app keeps a long raw trace for that app, without giving every helper
its own hour-long buffer. Older helper samples stay in saved history, and exited
process buffers are released after their data is safely written. There is still
a warm-up increase as the live history fills up; a fifteen-second memory number
does not describe the entire long-running session. A separate synthetic test runs
through an hour of a 61-process app's samples and requires its history allocation
estimate to stay below 2 MiB. That is the history store, not the whole app's RAM.

It runs without administrator privileges. That is convenient for everyday use,
but some protected processes will be unreadable. Deeper inspection, ETW capture,
and wider startup coverage are still future work.

## Try it

This is Windows-only for now. The local check script puts the installer, portable
EXE, and ZIP in `artifacts`. Setup asks whether you want background monitoring,
updates, and auto-start. All three are optional. Background mode puts the app in
the tray when you close the window; use Quit there to stop it completely.

[Download the installer](https://github.com/gmoddev/taskmonitor/releases/latest/download/TaskLensSetup.exe)
or get the portable ZIP from the [latest release](https://github.com/gmoddev/taskmonitor/releases/latest).

Updates check `gmoddev/taskmonitor` once at startup when enabled. If a newer
supported release exists, an Update button appears. Downloads and installation
happen after clicking it. There is no resident updater or periodic polling.
Close an older copy before opening an updated build.

To build it yourself on Windows with the MSVC Rust toolchain:

```powershell
cargo build --locked --release -j 1
```

For controls, storage locations, limits, and the test command, see the
[usage guide](docs/Usage.md). The [architecture notes](docs/Architecture.md) cover
how the collector and history tracking work.

The earlier [TaskLens project](https://github.com/gmoddev/TaskLens) was the reference
for this Rust version. This is a separate implementation, with the same interest
in understanding what applications are doing without making the monitor itself
another thing to worry about.
