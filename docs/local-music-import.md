# Local music import and artwork

Add your music directory (for example `~/Music`) in Library → Local, then rescan.
WebM/MKA metadata uses the system `ffprobe` command (provided by FFmpeg); if missing, the filename fallback still works.

- UTF-8 M3U and M3U8 files within watched folders become device playlists named `local: <filename without extension>`, displayed in Library → Albums and Library → Local → Albums instead of the main Playlists grid. They remain playlists internally so editing, track order and playback keep working. Playlists whose name starts with `local:` are not listed in the sidebar.
- Relative entries are resolved from the playlist's folder; absolute local paths and local file URIs also work. Only already-indexed audio tracks are imported. Duplicate tracks are omitted (matching the existing local playlist model).
- The same source path updates the same playlist when its resolved contents change. A missing/unreadable source, an empty playlist or an unresolved entry leaves the previous import intact. A new source with unresolved entries imports any indexed tracks it contains; a complete later scan updates it. Nothing deletes source files. A deleted imported playlist is recreated if its source is still present.
- Folder `cover.png` takes precedence over embedded album art (other standard cover filenames are supported). `artist.png` is used for artist cards/pages. Imported playlists use their folder cover, otherwise the first available track artwork, unless the user chooses a custom cover. Missing extracted artwork is regenerated on rescan.
- Rescanning refreshes playlists in the library. Source changes replace the imported ordering and membership; use a separate manually created playlist for edits that must be independent of the source.
