# Linux developer build; no system packages or release signing are installed.
.DEFAULT_GOAL := install
.PHONY: all install appimage bundle help

all: install

# Optional: APPIMAGE_DEST=/path/to/limusic.AppImage
# Optional: CARGO_TARGET_DIR=/path/to/cached/target
export APPIMAGE_DEST
export CARGO_TARGET_DIR

install:
	python3 scripts/local-appimage.py --install

appimage:
	python3 scripts/local-appimage.py

# Retry packaging and installation of an already compiled release binary.
bundle:
	python3 scripts/local-appimage.py --install --bundle-only

help:
	@printf '%s\n' 'make          Build, repair and atomically replace the installed AppImage' 'make appimage Build and repair only' 'make bundle  Retry packaging and installation without recompiling' 'APPIMAGE_DEST=... overrides the running AppImage path' 'CARGO_TARGET_DIR=... reuses an existing Cargo build cache'
