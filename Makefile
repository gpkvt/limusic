# Linux developer build; no system packages or release signing are installed.
.DEFAULT_GOAL := install
.PHONY: all install appimage help

all: install

# Optional: APPIMAGE_DEST=/path/to/limusic.AppImage
# Optional: CARGO_TARGET_DIR=/path/to/cached/target
export APPIMAGE_DEST
export CARGO_TARGET_DIR

install:
	python3 scripts/local-appimage.py --install

appimage:
	python3 scripts/local-appimage.py

help:
	@printf '%s\n' 'make          Build, repair and atomically replace the installed AppImage' 'make appimage Build and repair only' 'APPIMAGE_DEST=... overrides the running AppImage path' 'CARGO_TARGET_DIR=... reuses an existing Cargo build cache'
