"""Bounded native checks; test windows stay off the user's input desktop."""
import argparse
import ctypes
import json
import hashlib
import datetime
import platform
import os
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile
import tomllib


def Package(Root, Target):
    Artifacts = Root / "artifacts"
    Artifacts.mkdir(exist_ok=True)
    Version = tomllib.loads((Root / "Cargo.toml").read_text())["package"]["version"]
    Binary = Artifacts / "TaskLensMonitor.exe"
    try:
        shutil.copy2(Target / "release" / "tasklens-monitor.exe", Binary)
    except PermissionError:
        Binary = Artifacts / f"TaskLensMonitor-{Version}.exe"
        shutil.copy2(Target / "release" / "tasklens-monitor.exe", Binary)
    Setup = Artifacts / f"TaskLensSetup-{Version}.exe"
    shutil.copy2(Target / "release" / "tasklens-monitor.exe", Setup)
    Release = Artifacts / f"Release-{Version}"
    Release.mkdir(exist_ok=True)
    shutil.copy2(Binary, Release / "TaskLensMonitor.exe")
    shutil.copy2(Setup, Release / "TaskLensSetup.exe")
    Archive = Artifacts / f"TaskLensMonitor-{Version}-windows-x64.zip"
    with zipfile.ZipFile(Archive, "w", zipfile.ZIP_DEFLATED) as PackageFile:
        PackageFile.write(Binary, "TaskLensMonitor.exe")
        PackageFile.write(Setup, "TaskLensSetup.exe")
        PackageFile.write(Root / "README.md", "README.md")
        PackageFile.write(Root / "docs" / "Usage.md", "docs/Usage.md")
        PackageFile.write(Root / "docs" / "Architecture.md", "docs/Architecture.md")
        PackageFile.write(Root / "docs" / "Releases.md", "docs/Releases.md")
    shutil.copy2(Archive, Release / Archive.name)
    Checksums = "".join(f"{hashlib.sha256(P.read_bytes()).hexdigest()}  {P.name}\n" for P in sorted(Release.iterdir()) if P.is_file() and P.name != "SHA256SUMS.txt")
    (Release / "SHA256SUMS.txt").write_text(Checksums)
    Info = {"Version": Version, "Binary": str(Binary), "Installer": str(Setup), "ReleaseAssets": str(Release), "Bytes": Binary.stat().st_size,
        "SHA256": hashlib.sha256(Binary.read_bytes()).hexdigest(), "Platform": platform.platform(),
        "CreatedUtc": datetime.datetime.now(datetime.timezone.utc).isoformat()}
    (Artifacts / "BuildInfo.json").write_text(json.dumps(Info, indent=2))
    print("[TaskLens:Package] " + str(Archive))
    return Archive


def Main():
    Parser = argparse.ArgumentParser()
    Parser.add_argument("--skip-smoke", action="store_true")
    Parser.add_argument("--smoke-seconds", type=int, default=30)
    Arguments = Parser.parse_args()
    Root = Path(__file__).resolve().parents[1]
    os.chdir(Root)
    if os.name == "nt":
        ctypes.windll.kernel32.SetErrorMode(0x8003)
    Cargo = shutil.which("cargo") or str(Path.home() / ".cargo" / "bin" / "cargo.exe")
    Environment = os.environ.copy()
    Environment["PATH"] = str(Path(Cargo).parent) + os.pathsep + Environment.get("PATH", "")
    # Keep a running developer build untouched; reuse a separate incremental cache.
    Target = Root / "target" / "verify"
    Environment["CARGO_TARGET_DIR"] = str(Target)
    Flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    for Command in [
        [Cargo, "fmt", "--all", "--", "--check"],
        [Cargo, "test", "--locked", "-j", "1"],
        [Cargo, "test", "--locked", "--release", "-j", "1"],
        [Cargo, "build", "--locked", "--release", "-j", "1"],
    ]:
        print("[TaskLens:Checks] " + " ".join(Command), flush=True)
        Result = subprocess.run(Command, env=Environment, creationflags=Flags, capture_output=True, text=True)
        print(Result.stdout, end="")
        print(Result.stderr, end="")
        if Result.returncode:
            return Result.returncode
    if not Arguments.skip_smoke and os.name == "nt":
        ReportFile = Root / "artifacts" / "Smoke.json"
        ReportFile.unlink(missing_ok=True)
        Process = subprocess.Popen([str(Target / "release" / "tasklens-monitor.exe"),
            "--smoke-test", "--smoke-seconds", str(Arguments.smoke_seconds)], creationflags=Flags)
        try:
            Code = Process.wait(timeout=max(Arguments.smoke_seconds, 12) + 20)
        except subprocess.TimeoutExpired:
            Process.kill()
            Process.wait()
            print("[TaskLens:Checks] Hidden smoke test timed out; only its process was stopped.")
            return 2
        if Code:
            return Code
        Report = json.loads((Root / "artifacts" / "Smoke.json").read_text())
        print("[TaskLens:Checks] " + json.dumps(Report))
        if not Report.get("Passed"):
            return 1
    if os.name == "nt":
        Package(Root, Target)
    return 0


if __name__ == "__main__":
    sys.exit(Main())
