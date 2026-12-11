# Scrobbling and Discord

Last.fm lives in the title bar, next to the window controls, and ListenBrainz connects from
Settings ▸ Scrobbling. Both get the same cleaned-up track (the tab's preview shows what each
play counts as).

- **Last.fm**: click the Last.fm mark, approve Limusic in the browser tab that
  opens, and you're connected for good. Tracks scrobble at the halfway point (or
  four minutes, whichever comes first), which is Last.fm's own rule. Click again
  to see the account or disconnect.
- **ListenBrainz**: open the Scrobbling settings, paste the user token from
  [listenbrainz.org/settings](https://listenbrainz.org/settings/) and connect.
  Plays submit as `playing_now` on start and one `single` listen at the same
  halfway-or-four-minutes point. A new MetaBrainz account has to verify its email first, or
  ListenBrainz turns every listen away (the Scrobbling tab says so).
- **Discord**: click the Discord mark to toggle Rich Presence. Green dot means
  it's live. The card shows the track, artist, album art, and a progress bar, and
  it disappears when you pause.

## DLNA playback

Ordinary DLNA output already uses the normal scrobbling feed. Native server
playlists also submit now-playing and scrobbles to connected Last.fm and
ListenBrainz accounts, with the existing scrobbling preferences and metadata
rules. The speaker's confirmed playing position supplies observed listening
time; seeking, pausing, a lost connection or starting at a nonzero position
does not credit unobserved time. Duplicate tracks in a queue count as separate
plays when actually heard. LAN identifiers are not sent as YouTube URLs.

The desktop must remain running, connected to the selected native speaker and
able to observe its playback to scrobble it. Closing Limusic, suspending or
shutting down the computer does not stop the native queue, but scrobbling stops
until playback can be observed again. The native queue is not reconstructed
after restart, and missed tracks are not retroactively submitted. The older
independent MP3 relay snapshot is not a per-track scrobbling source.

Last.fm needs your own API credentials, and they are not in the repo. Get a key at
[last.fm/api/account/create](https://www.last.fm/api/account/create). Limusic looks for the
pair in three places and takes the first that has both:

1. `LIMUSIC_LASTFM_API_KEY` and `LIMUSIC_LASTFM_API_SECRET` in the environment.
2. A `lastfm.keys` file in the app's config directory, holding the same two names, one per
   line. That is `~/.config/com.limusic.desktop/lastfm.keys` on Linux,
   `~/Library/Application Support/com.limusic.desktop/lastfm.keys` on macOS, and
   `%APPDATA%\com.limusic.desktop\lastfm.keys` on Windows.
3. `src-tauri/lastfm.keys` at build time, which is how official release builds carry them.

Building from source? Either write the file in `src-tauri/` before building, and the values
are compiled in, or skip the rebuild by putting the same file in the config directory
afterwards. Without any of them everything else still builds and runs, and the Last.fm
button says where it looked for the file. The values are read at startup, so a file added while
the app is open is picked up on the next launch. Distribution packages should ship the
generic binary and let each user supply the file or the variables.

[Documentation index](README.md) · [Project README](../README.md)
