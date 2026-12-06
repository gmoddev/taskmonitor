# Releases and updates

TaskLens checks the public GitHub Releases API for `gmoddev/taskmonitor`, once per
monitor launch, only when the user enabled updates. Setup and smoke tests never
perform this check. There is no timer, connectivity watcher, sign-in prompt, or
scheduled retry. Offline, denied, missing-repository, and rate-limit responses
quietly produce no update button. The network worker exits when the check ends.

Only newer stable `vMAJOR.MINOR.PATCH` releases qualify. Drafts, prereleases, tags
with suffixes, missing executables, and assets without a SHA-256 digest are not
offered. The asset URL must belong to this exact repository. GitHub and its release
asset hosts are allowed HTTPS destinations; redirects are checked individually,
authentication and cookies are disabled, and normal Windows certificate validation
stays enabled. Metadata is limited to 1 MiB and images to 16 MiB. Connection/read
timeouts and an overall transfer budget bound failed or slow requests.

## Publish a release

1. Bump `Cargo.toml` and the four-part assembly version in the manifest together.
2. Run `python tools/Check.py`. This builds and tests without installing anything
   or changing the real sign-in registration.
3. Find the ready-to-upload files under `artifacts/Release-<version>`.
4. Create a public stable GitHub release named `v<version>` in
   `gmoddev/taskmonitor`. Upload **TaskLensMonitor.exe** and **TaskLensSetup.exe**
   using those exact asset names. The portable ZIP and `SHA256SUMS.txt` are optional
   additional downloads. GitHub's API-provided asset digest is used by the updater.
5. Verify the published executable's API `digest` is a `sha256:` value and that
   its release tag, executable, and manifest versions agree.

The build/check command does not create a GitHub repository, push source, or
publish a release. A repository without a public release will not offer updates.

## Applying an update

An available release adds an Update button. No file is downloaded until that
button is clicked. A failed download can be retried explicitly through the same
button, without another release-metadata check. Disabling updates cancels the
session's pending transfer; enabling it takes effect on the next launch.

The downloaded image must match the size and SHA-256 digest from the release API
and be a TaskLens Windows x64 GUI executable. A local maintenance copy then waits
for the exact original process identity to exit, verifies both original and new
image hashes, keeps one `.previous.exe` rollback copy, and replaces the original
file. If launching the replacement fails, it restores the backup. A successful
process launch is not a full application-health guarantee. An installed copy's
uninstall entry is updated to the new version. Portable copies update in place
when their directory is writable.

The helper exists only for a user-triggered update/uninstall. It never elevates,
force-terminates processes, runs a shell script, or remains as a resident service.
Maintenance failures go to the bounded log. Cached maintenance files live in the
application's data directory. A checksum fetched over GitHub HTTPS verifies
download integrity; it is not an independent publisher signature.
