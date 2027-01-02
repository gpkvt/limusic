# Changelog

This file lists what this fork changes compared to [SimoHypers/limusic](https://github.com/SimoHypers/limusic). For changes of the original project, see its [releases](https://github.com/SimoHypers/limusic/releases). The fork has not published releases of its own.

The entries up to January 2027 were collected afterwards from the merged pull requests.

## Unreleased

### Speakers and DLNA

- Play to UPnP/DLNA speakers and speaker groups, with optional autonomous playback that continues on the speaker.
- Discover FRITZ!Box and other media servers, play their tracks directly, and use their playlists in the normal library and player, with search, artwork and a local cache.
- Play whole FRITZ!Box playlists autonomously on QPlay speakers.
- Find standalone Libratone speakers and group members, show their firmware, and control their volume one by one or together with the system volume.
- Recover playback after a speaker disconnects, and prepare the next track earlier.
- Scrobble playback that runs on the speaker itself.

### Library and history

- Import local M3U playlists, WebM and MKA metadata, and artwork from folders.
- Import listening history from files and connected accounts.
- Save the queue as a playlist.
- Search and sort playlists in the sidebar, which no longer lists `local:` playlists.
- Share drafts of the lyric editor with the native app.

### Fixes

- Keep local media activity from pausing playback on remote speakers.
- Keep imported listening totals independent of the song metadata, and add missing track durations to the Last.fm history.
- Count listens once after a device is linked again, and protect the device identity in backups.
- Handle failed preconditions of the YouTube client VISIONOS 0.1.

### Installation

- `make` and `make install` pull the fork, build an AppImage, replace the installed copy with a backup, and restart the app. `make replace` leaves the running app alone.
- Repair and repackage existing local AppImages without compiling again.
