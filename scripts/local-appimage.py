#!/usr/bin/env python3
"""Build a Linux x86_64 AppImage and optionally replace the installed copy."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import select
import stat
import time
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FALLBACK = Path.home() / ".local/opt/limusic/limusic.AppImage"


def process_image(process):
    """Return the AppImage path for this user's desktop process, not its workers."""
    try:
        if process.stat().st_uid != os.getuid():
            return None
        if (process / "exe").readlink().name != "limusic-app":
            return None
        args = (process / "cmdline").read_bytes().split(b"\0")
        if b"--dlna-autonomous-worker" in args:
            return None
        for entry in (process / "environ").read_bytes().split(b"\0"):
            if entry.startswith(b"APPIMAGE="):
                path = Path(os.fsdecode(entry[len(b"APPIMAGE="):]))
                if path.is_absolute():
                    return path.resolve()
    except OSError:
        # Processes can exit while /proc is being inspected.
        pass
    return None


def running_processes():
    """Map desktop PIDs to their actual AppImage locations."""
    processes = {}
    for process in Path("/proc").iterdir():
        if process.name.isdecimal():
            image = process_image(process)
            if image is not None:
                processes[int(process.name)] = image
    return processes


def running_images():
    return set(running_processes().values())


def stop_desktop(target):
    """Signal only matching desktop processes, using PID handles to avoid PID reuse."""
    if not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
        raise RuntimeError("Restart requires Linux pidfd support (Python 3.9+)")
    handles = []
    try:
        for pid, image in running_processes().items():
            if image != target:
                continue
            try:
                fd = os.pidfd_open(pid)
            except ProcessLookupError:
                continue
            handles.append(fd)
            if process_image(Path("/proc") / str(pid)) != target:
                handles.pop()
                os.close(fd)
                continue
            try:
                signal.pidfd_send_signal(fd, signal.SIGTERM)
            except ProcessLookupError:
                pass
        if handles:
            _, _, _ = select.select(handles, [], [], 0)
            deadline = time.monotonic() + 15
            pending = set(handles)
            while pending and time.monotonic() < deadline:
                ready, _, _ = select.select(list(pending), [], [], max(0, deadline - time.monotonic()))
                pending.difference_update(ready)
            if pending:
                raise RuntimeError("Limusic did not stop after SIGTERM; quit it manually and retry")
        if target in running_images():
            raise RuntimeError("Limusic restarted while stopping; quit it manually and retry")
    finally:
        for fd in handles:
            os.close(fd)


def launch_desktop(target):
    # Use the caller's desktop session, not the build-only AppImage environment.
    logdir = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "limusic"
    logdir.mkdir(parents=True, exist_ok=True)
    logfile = logdir / "local-restart.log"
    with logfile.open("ab") as log:
        proc = subprocess.Popen([str(target)], cwd=target.parent, stdin=subprocess.DEVNULL,
                                stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    time.sleep(2)
    if proc.poll() is not None and target not in running_images():
        raise RuntimeError(f"New AppImage exited (status {proc.returncode}); see {logfile}")
    print(f"Launched: {target} (log: {logfile})", flush=True)


def digest_file(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build_fingerprint(env, cli_version):
    """Hash tracked and non-ignored source/build inputs, not generated outputs or docs."""
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        cwd=ROOT, env=env,
    ).split(b"\0")
    digest = hashlib.sha256()
    # Include build inputs that can be ignored (e.g. optional compile-time credentials).
    paths += [b"src-tauri/lastfm.keys", b"src-tauri/cipher_configs.json"]
    for raw in sorted(set(paths)):
        if not raw:
            continue
        name = os.fsdecode(raw)
        if not (name.startswith(("crates/", "src-tauri/", "ui/", ".cargo/"))
                or name in {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "rust-toolchain",
                            "scripts/local-appimage.py", "scripts/fix-appdir-tls.sh",
                            "player_configs.json"}):
            continue
        path = ROOT / name
        digest.update(raw + b"\0")
        if path.is_symlink():
            digest.update(os.fsencode(os.readlink(path)) + b"\0")
        digest.update(digest_file(path).encode() if path.is_file() else b"missing")
    for command in (["rustc", "-Vv"], ["cargo", "--version"], ["node", "--version"], ["pnpm", "--version"]):
        digest.update(subprocess.check_output(command, cwd=ROOT, env=env) + b"\0")
    digest.update(cli_version.encode())
    for name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET", "CC", "CXX",
                 "CFLAGS", "CXXFLAGS", "LDFLAGS", "PKG_CONFIG_PATH", "LIMUSIC_LASTFM_API_KEY",
                 "LIMUSIC_LASTFM_API_SECRET"):
        digest.update(name.encode() + b"\0" + env.get(name, "").encode() + b"\0")
    return digest.hexdigest()


def fork_build_version(base, env):
    """Use the latest fork merge on the first-parent history, not the upstream PRs."""
    explicit = env.get("PR_NUMBER")
    if explicit:
        if not re.fullmatch(r"[1-9][0-9]*", explicit):
            raise RuntimeError("PR_NUMBER must be a positive integer")
        return f"{base}-pr.{explicit}"
    subjects = subprocess.check_output(
        ["git", "log", "--first-parent", "--format=%s"], cwd=ROOT, env=env, text=True
    )
    for subject in subjects.splitlines():
        match = re.match(r"Merge pull request #([1-9][0-9]*) from gpkvt/", subject)
        if match:
            return f"{base}-pr.{match.group(1)}"
    return base


def valid_recorded_version(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?", value)


def existing_bundle_version(bundle, base, repair_only):
    """Never label an old binary with the latest checkout's PR number."""
    if repair_only:
        marker = bundle / "limusic.AppDir" / ".limusic-build-version"
        try:
            recorded = marker.read_text().strip()
            if valid_recorded_version(recorded):
                return recorded
        except OSError:
            pass
        desktop = bundle / "limusic.AppDir/usr/share/applications/limusic.desktop"
        try:
            for line in desktop.read_text().splitlines():
                if line.startswith("X-AppImage-Version="):
                    recorded = line.partition("=")[2].strip()
                    if valid_recorded_version(recorded):
                        return recorded
        except OSError:
            pass
    else:
        binary = bundle.parents[1] / "limusic-app"
        try:
            record = json.loads(binary.with_name("limusic-app.build-version.json").read_text())
            if valid_recorded_version(record.get("version")) and record.get("sha256") == digest_file(binary):
                return record["version"]
        except (OSError, ValueError, AttributeError):
            pass
    print(f"No verified version metadata for existing build; using base version {base}.", flush=True)
    return base


def record_bundle_version(bundle, version):
    appdir = bundle / "limusic.AppDir"
    marker = appdir / ".limusic-build-version"
    if marker.is_symlink() or (marker.exists() and not marker.is_file()):
        raise RuntimeError(f"Unsafe AppDir version marker: {marker}")
    marker.write_text(version + "\n")
    marker.chmod(0o644)
    binary = bundle.parents[1] / "limusic-app"
    if binary.is_file():
        record = binary.with_name("limusic-app.build-version.json")
        fd, temporary = tempfile.mkstemp(prefix=".limusic-version-", dir=record.parent)
        try:
            with os.fdopen(fd, "w") as stream:
                json.dump({"version": version, "sha256": digest_file(binary)}, stream)
            os.replace(temporary, record)
        finally:
            Path(temporary).unlink(missing_ok=True)


def cached_image(artifact, stamp, fingerprint):
    try:
        validate_image(artifact)
        data = json.loads(stamp.read_text())
        return data == {"inputs": fingerprint, "artifact": digest_file(artifact)}
    except (OSError, RuntimeError, ValueError):
        return False


def record_image(artifact, stamp, fingerprint):
    fd, temporary = tempfile.mkstemp(prefix=".limusic-build-", dir=stamp.parent)
    try:
        with os.fdopen(fd, "w") as stream:
            json.dump({"inputs": fingerprint, "artifact": digest_file(artifact)}, stream)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, stamp)
    finally:
        Path(temporary).unlink(missing_ok=True)


def destination(images):
    override = os.environ.get("APPIMAGE_DEST")
    if override:
        return Path(override).expanduser().resolve()
    if len(images) > 1:
        raise RuntimeError("Multiple Limusic AppImages are running; set APPIMAGE_DEST explicitly")
    return next(iter(images), FALLBACK.resolve())


def run(*args, cwd=ROOT, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def run_packaging(cli, action, override, env):
    """Stream diagnostics; recover only from the final AppDir permissions check."""
    command = [*cli, action, "--verbose", "--bundles", "appimage", "--config", override]
    permission_error = False
    rejected_appdir = False
    with subprocess.Popen(command, cwd=ROOT, env=env, umask=0o022,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, errors="replace", bufsize=1) as process:
        for line in process.stdout:
            print(line, end="", flush=True)
            if "Problem: this file has mode" in line or "Problem: this program/script has mode" in line:
                permission_error = True
            if "appimagetool: found " in line and "ERROR(S) in the AppDir" in line:
                rejected_appdir = True
        status = process.wait()
    if status == 0:
        return True
    if permission_error and rejected_appdir:
        print("AppDir permission check failed; repairing and repacking without recompiling.", flush=True)
        return False
    raise subprocess.CalledProcessError(status, command)


def validate_image(path):
    if not path.is_file() or path.stat().st_size <= 11:
        raise RuntimeError(f"No valid AppImage produced: {path}")
    with path.open("rb") as stream:
        header = stream.read(11)
    if header[:4] != b"\x7fELF" or header[8:11] != b"AI\x02":
        raise RuntimeError(f"Expected a type-2 ELF AppImage: {path}")
    if not os.access(path, os.X_OK):
        raise RuntimeError(f"AppImage is not executable: {path}")


def atomic_copy(source, target):
    """Stage on the destination filesystem, then rename, never truncate a live image."""
    fd, temporary = tempfile.mkstemp(prefix=f".{target.name}.", dir=target.parent)
    try:
        with os.fdopen(fd, "wb") as output, source.open("rb") as input_file:
            shutil.copyfileobj(input_file, output)
            output.flush()
            os.fchmod(output.fileno(), 0o755)
            os.fsync(output.fileno())
        os.replace(temporary, target)
    finally:
        Path(temporary).unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--install", action="store_true")
    parser.add_argument("--restart", action="store_true", help="Reuse a verified build if current, then stop and relaunch the desktop")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--bundle-only", action="store_true",
                      help="Package an existing release binary without rebuilding")
    mode.add_argument("--repair-only", action="store_true",
                      help="Fix and repack the existing AppDir; do not run any build tools")
    args = parser.parse_args()
    if args.restart and not args.install:
        parser.error("--restart requires --install")
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise RuntimeError("The existing AppDir repair script requires Linux x86_64")
    if os.getuid() == 0:
        raise RuntimeError("Run as your desktop user, not root")
    images = running_images()
    target = destination(images) if args.install else None
    env = os.environ.copy()
    # An empty exported make variable is not a valid Cargo target directory.
    if not env.get("CARGO_TARGET_DIR"):
        env.pop("CARGO_TARGET_DIR", None)
    if env.get("CARGO_TARGET_DIR"):
        env["CARGO_TARGET_DIR"] = str(Path(env["CARGO_TARGET_DIR"]).expanduser().resolve())
    env.update(NO_STRIP="true", APPIMAGE_EXTRACT_AND_RUN="1", LIMUSIC_LOCAL_APPIMAGE="1")
    env.pop("TAURI_SIGNING_PRIVATE_KEY", None)
    env.pop("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", None)
    if args.repair_only:
        # The failed packaging step already left a complete AppDir. No Cargo,
        # Tauri, Node, or Git commands are needed to recover it.
        target_dir = Path(env.get("CARGO_TARGET_DIR", str(ROOT / "target")))
    else:
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT, env=env
        ))
        target_dir = Path(metadata["target_directory"])
    bundle = target_dir / "release/bundle/appimage"
    config = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())
    base_version = config["version"]
    if args.repair_only or args.bundle_only:
        app_version = existing_bundle_version(bundle, base_version, args.repair_only)
    else:
        app_version = fork_build_version(base_version, env)
    print(f"AppImage version: {app_version}", flush=True)
    artifact = bundle / f'{config["productName"]}_{app_version}_amd64.AppImage'
    if artifact.resolve() in images or (target is not None and artifact.resolve() == target):
        raise RuntimeError("Build output is also the installed/running AppImage; use another CARGO_TARGET_DIR")
    if artifact.is_symlink():
        raise RuntimeError("Refusing to overwrite a symlink at the build output")
    if target is not None and target.exists() and not stat.S_ISREG(target.stat().st_mode):
        raise RuntimeError(f"Not a regular installation file: {target}")

    if args.repair_only:
        appdir = bundle / "limusic.AppDir"
        if appdir.is_symlink() or not appdir.is_dir():
            raise RuntimeError(f"No existing AppDir at {appdir}; set CARGO_TARGET_DIR to the failed build's target directory")
        if not (appdir / "usr/bin/limusic-app").is_file() or not (appdir / "AppRun").is_file() or not (appdir / "usr/share/applications/limusic.desktop").is_file():
            raise RuntimeError(f"Existing AppDir is incomplete: {appdir}; no rebuild attempted")
        # Do not mark an arbitrary previously deployed AppDir as matching current source.
        artifact.with_name(artifact.name + ".build.json").unlink(missing_ok=True)
        print(f"Repairing and repacking existing AppDir: {appdir} (no rebuild)", flush=True)
        run("bash", str(ROOT / "scripts/fix-appdir-tls.sh"), str(bundle), str(artifact), env=env)
        validate_image(artifact)
        print(f"Recovered: {artifact}", flush=True)
    else:
        cli = ["tauri"] if shutil.which("tauri") else ["cargo", "tauri"]
        version = subprocess.check_output([*cli, "--version"], cwd=ROOT, env=env, text=True).strip()
        print(f"Using {version}", flush=True)
        if not version.endswith(" 2.11.5"):
            print("Note: upstream Linux release CI pins Tauri CLI 2.11.5; other versions may package differently.", flush=True)
        stamp = artifact.with_name(artifact.name + ".build.json")
        fingerprint = None if args.bundle_only else build_fingerprint(env, version)
        if args.restart and not args.bundle_only and cached_image(artifact, stamp, fingerprint):
            print(f"Reusing verified AppImage: {artifact}", flush=True)
        else:
            if args.bundle_only:
                stamp.unlink(missing_ok=True)
                binary = bundle.parents[1] / "limusic-app"
                if not binary.is_file() or not os.access(binary, os.X_OK):
                    raise RuntimeError(f"No compiled release binary at {binary}; run make first")
                print(f"Packaging existing binary: {binary} (source changes will not be compiled)", flush=True)
            else:
                stamp.unlink(missing_ok=True)
                run("pnpm", "install", "--frozen-lockfile", cwd=ROOT / "ui", env=env)
                run("pnpm", "build", cwd=ROOT / "ui", env=env)
            # Remove only this version's stale output so a missing bundle cannot be mistaken for success.
            artifact.unlink(missing_ok=True)
            override = json.dumps({
                "version": app_version,
                "build": {"beforeBuildCommand": ""},
                "bundle": {"createUpdaterArtifacts": False},
            })
            # Tauri hides linuxdeploy stderr in its default mode. Always show the underlying diagnostics.
            action = "bundle" if args.bundle_only else "build"
            if not args.bundle_only:
                (bundle.parents[1] / "limusic-app.build-version.json").unlink(missing_ok=True)
            packaged = run_packaging(cli, action, override, env)
            if packaged:
                validate_image(artifact)
            elif not (bundle / "limusic.AppDir").is_dir():
                raise RuntimeError("Packaging failed before producing an AppDir; cannot repair")
            record_bundle_version(bundle, app_version)
            # Give the repair script the exact output path, including when appimagetool
            # rejected permissions and did not produce an AppImage at all.
            run("bash", str(ROOT / "scripts/fix-appdir-tls.sh"), str(bundle), str(artifact), env=env)
            validate_image(artifact)
            print(f"Built: {artifact}", flush=True)
            if not args.bundle_only and build_fingerprint(env, version) == fingerprint:
                record_image(artifact, stamp, fingerprint)
            elif not args.bundle_only:
                print("Build inputs changed during compilation; not marking this artifact reusable.", flush=True)

    if target is not None:
        # Recheck at installation time: do not touch an unexpected image after a long build.
        current_images = running_images()
        if not os.environ.get("APPIMAGE_DEST") and current_images and current_images != {target}:
            raise RuntimeError("Running AppImage changed during the build; set APPIMAGE_DEST explicitly")
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.exists():
            validate_image(target)
            previous = target.with_name(target.name + ".previous")
            atomic_copy(target, previous)
            print(f"Backup: {previous}", flush=True)
        if args.restart:
            stop_desktop(target)
        atomic_copy(artifact, target)
        print(f"Installed: {target}", flush=True)
        if args.restart:
            launch_desktop(target)
        elif target in current_images:
            print("Quit Limusic from its tray and reopen it to load the new version.", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.CalledProcessError, ValueError, KeyError) as error:
        raise SystemExit(f"Limusic build/install failed: {error}") from None
