# TaskLens Monitor implementation

One non-elevated Windows process owns a native message loop and one collector
worker. No framework runtime, bundled database engine, service, driver, resident
launcher, or extra resident process is required. The MSVC C runtime is statically
linked. Setup/update support shares the same executable, using Windows HTTP and
cryptography APIs plus `serde_json` for bounded release metadata parsing.

## Collection and identities

`collector.rs` owns process queries, counters, system memory, window observations,
worker scheduling, publication, and storage requests. Temporary process handles
use RAII. A stable identity combines PID and creation time. Unknown creation times
produce observation-scoped identities and receive no persistent series. Creation
time is checked against the ToolHelp snapshot boundary to reject newer reused PIDs.
Command-line inspection validates creation time before and after the query.

Names and paths are shared `Arc<str>` metadata, cached by validated identity.
Snapshots are immutable `Arc<Snapshot>` publications; watched updates use copy-on-
write and share static strings. The UI never performs target-process queries.

`model.rs` retains application membership across hiding windows and anchor exits.
Reported parents require validated identities and creation ordering; historical
edges never attach to a reused parent PID. Separate visible window owners and
known Windows launcher boundaries avoid broad ancestry-based over-grouping.
Ancestry is inferred association, not a security or causal ownership guarantee.
Incomplete snapshots do not replace the persistent relationship tracker.

Application memory changes decompose exactly when readable:
`total = continuing growth + added members - removed members`.
Unknown contributions remain unavailable, never zero. Commit and private resident
memory remain separate; incomplete aggregate resident data is not plotted.

## Histories, events, and persistence

`history.rs` owns bounded raw deques, independent minute-floor summaries, cached
trends, and capacity estimates. Ordinary retention cannot satisfy a 15-minute
detector by itself, so the collector analyzes minute summaries separately. Analysis
runs at most every five seconds per series, with missing data invalidating cached
rates immediately. Rates recover over a continuous valid tail after a gap.
Composition changes preserve a descriptive total slope but inhibit sustained
growth findings. Budget pressure trims old ordinary samples before watched ones.
Only explicit watch rows retain long raw buffers; watched group members keep
one-second sampling with ordinary raw retention. A successful disk flush retires
departed series after a complete inventory. Unsaved samples and live application
anchors remain protected. This avoids multiplying an hour-long buffer by every
helper in a frequently changing process tree. Selected live graphs refresh saved
history every 30 seconds and keep their previous accepted disk view while loading.

`events.rs` compares complete discovery passes. Baselines do not invent process
launches, exits, or startup registrations. Membership, observed lifecycle, survivor,
startup, and sustained-growth events carry evidence and coverage qualifiers.
`startup.rs` preserves last-known inventories on failed/oversized scans, uses
native change handles, and repairs failed notification rearming.

`storage.rs` dynamically loads System32's SQLite API. One collector-owned connection
uses prepared statements, transactions, bounded cache/page counts, and incremental
maintenance. Static series are registered on discovery, so a process that exits
between minute flushes can still retain its samples. Recordings are explicit IDs;
live lookup is scoped to its recording and older lookup requires an explicit
series choice. Aggregation retains extrema, endpoint validity, and separate flags
for membership changes and unavailable observations. A companion flags table keeps
the existing sample schema writable by an older concurrently running recorder.
Legacy incomplete buckets retain an explicit ambiguous-coverage label; their
lost original detail cannot be reconstructed. Valid isolated observations render
as points instead of disappearing when a connecting line would be misleading.
Compaction includes existing coarse buckets so a later pass cannot discard an
earlier peak. A hard database page cap and pressure retirement bound storage;
seven-day retention is a goal, not guaranteed under arbitrary process churn.

The worker waits on a native wake event and startup notification handles, with
five-second discovery, one-second watched updates, and 30-second reconciliation
deadlines. There is no routine one-second idle poll. UI requests and shutdown wake
it immediately. Pending samples/events flush on clean stop. See README for exact
retention, cardinality, buffer, and disk bounds.

## Native interface

`ui.rs` manages virtualized native controls, numeric projections, selection,
themes, and commands. `ui/theme.rs`, `ui/graph.rs`, `ui/inspector.rs`, and
`ui/capture.rs` isolate drawing, graph interaction, selectable inspection, and
hidden verification. Metadata and icons load on demand on the collector, bounded
to 128 paths. Version resource company strings are explicitly unverified.

Windows calls can synchronously reenter callbacks. Owner-data and drawing callbacks
read a separate immutable row projection and palette, not the mutably borrowed
controller. Selection and command changes are posted to the message loop. Printing
and destruction happen without retaining that controller borrow. The graph owns
its reusable bitmap/DC and releases/reallocates them on resize, bounded to 4 MiB;
larger charts draw directly. Native GDI resources are restored and released.

Collector messages trigger projections; normal operation has no UI timer.
Minimized windows skip routine projections until restored. Painting uses cached
data only, and sorting uses projected numeric keys. Selection fields can be copied
from a scrolling read-only native edit control. High contrast overrides chosen
themes; manual accessibility qualification is still required.

`diagnostics.rs` samples this process's private memory peaks, CPU, process file I/O,
GDI/USER counts, scheduling delay, and dropped history points. CPU is expressed as
percent of one logical CPU; peak interval CPU is not an instantaneous maximum.
History allocation is an estimate using capacities, not an allocator census.
Diagnostics remain visible and are exported in the hidden smoke report.

## Qualification

Unit/model tests and an isolated native integration test run through `tools/Check.py`.
The smoke UI creates a private desktop with no switch access and never makes it
the input desktop. Visible-window paint behavior can be tested there without
displaying windows or taking focus from the user. Theme regressions check update
regions on every control before interaction or forced screenshot rendering.
Tests simulate seven days of timestamps and database aging; they do not replace
24-hour or seven-day wall-clock soak qualification. No registry startup entries,
machine settings, foreground windows, or unrelated processes are modified by tests.

`lifecycle.rs` owns explicit per-user installation, preferences, sign-in
registration, a Start menu link, and transient maintenance. `setup.rs` provides the
three-question native installer and settings window. `updates.rs` performs at most
one opt-in release check per monitor process. Downloads run only after a click;
no network worker or helper remains resident after its work. `ui/tray.rs` handles
background close/show/quit behavior. Smoke tests never install or register startup.

The next separate phases are configurable saved column sets,
privilege-separated optional inspection, broader startup locations, selected ETW
capture, external tools, comparison views, and long-running release qualification.
They must not be represented as implemented.
