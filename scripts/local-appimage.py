#!/usr/bin/env python3
"""Build a Linux x86_64 AppImage and optionally replace the installed copy."""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import stat
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FALLBACK = Path.home() / ".local/opt/limusic/limusic.AppImage"


def running_images():
    """Only inspect this user's real Limusic executable, not unrelated AppImages."""
    images = set()
    for process in Path("/proc").iterdir():
        if not process.name.isdecimal():
            continue
        try:
            if process.stat().st_uid != os.getuid():
                continue
            if (process / "exe").readlink().name != "limusic-app":
                continue
            args = (process / "cmdline").read_bytes().split(b"\0")
            if b"--dlna-autonomous-worker" in args:
                continue
            for entry in (process / "environ").read_bytes().split(b"\0"):
                if entry.startswith(b"APPIMAGE="):
                    path = Path(os.fsdecode(entry[len(b"APPIMAGE="):]))
                    if path.is_absolute() and path.is_file():
                        images.add(path.resolve())
        except (OSError, PermissionError):
            # Processes can exit while /proc is being inspected.
            continue
    return images


def destination(images):
    override = os.environ.get("APPIMAGE_DEST")
    if override:
        return Path(override).expanduser().resolve()
    if len(images) > 1:
        raise RuntimeError("Multiple Limusic AppImages are running; set APPIMAGE_DEST explicitly")
    return next(iter(images), FALLBACK.resolve())


def run(*args, cwd=ROOT, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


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
    parser.add_argument("--bundle-only", action="store_true",
                        help="Package an existing release binary without rebuilding")
    args = parser.parse_args()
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
    env.update(NO_STRIP="true", APPIMAGE_EXTRACT_AND_RUN="1")
    env.pop("TAURI_SIGNING_PRIVATE_KEY", None)
    env.pop("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", None)
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT, env=env
    ))
    bundle = Path(metadata["target_directory"]) / "release/bundle/appimage"
    config = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())
    artifact = bundle / f'{config["productName"]}_{config["version"]}_amd64.AppImage'
    if artifact.resolve() in images or (target is not None and artifact.resolve() == target):
        raise RuntimeError("Build output is also the installed/running AppImage; use another CARGO_TARGET_DIR")
    if artifact.is_symlink():
        raise RuntimeError("Refusing to overwrite a symlink at the build output")
    if target is not None and target.exists() and not stat.S_ISREG(target.stat().st_mode):
        raise RuntimeError(f"Not a regular installation file: {target}")

    cli = ["tauri"] if shutil.which("tauri") else ["cargo", "tauri"]
    version = subprocess.check_output([*cli, "--version"], cwd=ROOT, env=env, text=True).strip()
    print(f"Using {version}", flush=True)
    if not version.endswith(" 2.11.5"):
        print("Note: upstream Linux release CI pins Tauri CLI 2.11.5; other versions may package differently.", flush=True)
    if args.bundle_only:
        binary = bundle.parents[1] / "limusic-app"
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise RuntimeError(f"No compiled release binary at {binary}; run make first")
        print(f"Packaging existing binary: {binary} (source changes will not be compiled)", flush=True)
    else:
        run("pnpm", "install", "--frozen-lockfile", cwd=ROOT / "ui", env=env)
        run("pnpm", "build", cwd=ROOT / "ui", env=env)
    # Remove only this version's stale output so a missing bundle cannot be mistaken for success.
    artifact.unlink(missing_ok=True)
    override = json.dumps({
        "build": {"beforeBuildCommand": ""},
        "bundle": {"createUpdaterArtifacts": False},
    })
    # Tauri hides linuxdeploy stderr in its default mode. Always show the underlying diagnostics.
    action = "bundle" if args.bundle_only else "build"
    run(*cli, action, "--verbose", "--bundles", "appimage", "--config", override, env=env)
    validate_image(artifact)
    # The existing repair script selects the first version in a directory. Give it only the
    # newly built artifact and AppDir, even when the shared Cargo cache holds older versions.
    with tempfile.TemporaryDirectory(prefix="limusic-repair-") as directory:
        stage = Path(directory)
        (stage / artifact.name).symlink_to(artifact)
        (stage / "limusic.AppDir").symlink_to(bundle / "limusic.AppDir", target_is_directory=True)
        run("bash", str(ROOT / "scripts/fix-appdir-tls.sh"), str(stage), env=env)
    validate_image(artifact)
    print(f"Built: {artifact}", flush=True)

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
        atomic_copy(artifact, target)
        print(f"Installed: {target}", flush=True)
        if target in current_images:
            print("Quit Limusic from its tray and reopen it to load the new version.", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.CalledProcessError, ValueError, KeyError) as error:
        raise SystemExit(f"Limusic build/install failed: {error}") from None
