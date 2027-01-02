# Linux developer build; no system packages or release signing are installed.
.DEFAULT_GOAL := install
.PHONY: all install replace appimage bundle bundle-restart repair restart update pull help

all: install

# Optional: APPIMAGE_DEST=/path/to/limusic.AppImage
# Optional: CARGO_TARGET_DIR=/path/to/cached/target
export APPIMAGE_DEST
export CARGO_TARGET_DIR
# Optional PR_NUMBER overrides automatic fork merge detection for a new build.
export PR_NUMBER

# Select Node 22 for the entire build, including pnpm and child processes.
# fnm must be on PATH with Node 22 installed.
NODE_BUILD := fnm exec --using=22 --

pull:
	bash scripts/update-and-replace.sh --pull-only

# Pull, build, install and restart the desktop app.
install:
	@if [ -t 1 ]; then clear || true; fi
	$(MAKE) restart

# Install without stopping the running app.
replace: pull
	$(NODE_BUILD) python3 scripts/local-appimage.py --install

restart: pull
	$(NODE_BUILD) python3 scripts/local-appimage.py --install --restart

appimage: pull
	$(NODE_BUILD) python3 scripts/local-appimage.py

# Retry packaging and installation of an already compiled release binary.
bundle:
	python3 scripts/local-appimage.py --install --bundle-only

bundle-restart:
	python3 scripts/local-appimage.py --install --bundle-only --restart

repair:
	bash scripts/update-and-replace.sh

update: restart

help:
	@printf '%s\n' 'make / make install  Clear the terminal, pull, build if needed, replace and restart' 'make replace  Build and replace the AppImage without stopping the running app' 'make restart  Reuse a current build or rebuild, stop, replace and relaunch' 'make appimage Build and repair only' 'make bundle  Retry packaging and installation without recompiling' 'make bundle-restart  Package the existing binary, replace and restart' 'make repair   Repack existing AppDir, replace and restart (no build)' 'make update   Fast-forward the fork, build if needed, replace and restart' 'APPIMAGE_DEST=... overrides the running AppImage path' 'CARGO_TARGET_DIR=... reuses an existing Cargo build cache' 'PR_NUMBER=... overrides the fork PR version suffix for new builds' 'Full builds fast-forward origin/master first; local tracked changes or divergent commits stop the build' 'Build targets require fnm with Node.js 22 installed'
