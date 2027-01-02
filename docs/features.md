# Features

<table>
<tr>
<td width="50%" valign="top">

**Listening**

- Ad-free, straight from YouTube's API
- Gapless, with loudness normalization
- Radio and automix keep the queue going
- Music videos, live radio and podcasts
- Tempo, pitch and reverb, with presets
- Your own local files too, including [M3U playlists, WebM/MKA metadata and folder artwork](local-music-import.md)
- [DLNA speaker playback](dlna-output.md) (requires system FFmpeg)

</td>
<td width="50%" valign="top">

**Lyrics**

- Synced, word by word where the source has it
- Duets, background vocals and translations
- Nine sources, in the order you choose
- [Limusic Lyrics](https://limusic.app/lyrics/): sync a song yourself in the editor
- Karaoke takes the vocals out, on your computer

</td>
</tr>
<tr>
<td valign="top">

**Your library**

- Sign in, with several accounts at once
- Playlists, likes, saved albums and artists, uploads
- Create, edit and reorder playlists
- Search playlist titles right in the sidebar, and sort them by last played or date created. YouTube doesn't share creation dates, so a playlist not made in this app goes by when its oldest track was added; playlists with no known date come last
- History in YouTube Music's own day buckets
- Listening stats, counted on your device
- Search that previews as you type

</td>
<td valign="top">

**Together**

- Listen Together rooms with friends
- Link [Limusic for Android](https://github.com/SimoHypers/limusic-android) and move the music between them
- Last.fm and ListenBrainz scrobbling
- Discord Rich Presence

</td>
</tr>
<tr>
<td valign="top">

**On your desktop**

- Mini player and fullscreen theater mode
- Tray icon, optional start on login
- Media keys and now playing on every OS
- `Ctrl+K` to search, `Ctrl+H` for every shortcut
- Self-updating builds

</td>
<td valign="top">

**Make it yours**

- Accent palettes, custom colors and fonts
- Adaptive colors from the playing cover
- Material You, or your wallpaper's colors through Matugen, wallust or pywal
- A custom app icon
- Twenty-six languages, more on [Weblate](https://hosted.weblate.org/projects/limusic/)

</td>
</tr>
</table>

## Screenshots

<table>
  <tr>
    <td><img src="../website/src/assets/screen-playlist.webp" alt="A playlist in Limusic"></td>
    <td><img src="../website/src/assets/screen-lyrics.webp" alt="Word-by-word synced lyrics"></td>
  </tr>
  <tr>
    <td><img src="../website/src/assets/screen-album.webp" alt="An album page, colors adapted to the cover"></td>
    <td><img src="../website/src/assets/screen-video.webp" alt="A music video playing with lyrics alongside"></td>
  </tr>
</table>

### Additional fork features

- Browse FRITZ!Box and other UPnP media servers and send tracks directly to a selected DLNA speaker.
- Experimental native QPlay playlist handoff, which requires compatible speakers and independently reachable media URLs.
- Experimental independent desktop relay for finite playback snapshots.
- **Save queue as playlist** in the queue panel creates a new local or YouTube Music playlist using the current queue order, including earlier tracks and loaded autoplay suggestions. Existing playlist duplicate rules apply. Local files require a device playlist; queues containing unsupported DLNA media-server tracks cannot be saved. Playback continues unchanged.

See [DLNA speaker output](dlna-output.md) for limitations and hardware-validation status.

[Documentation index](README.md) · [Project README](../README.md)

### Global hotkeys on COSMIC

On COSMIC Wayland, enable Global Hotkeys in Limusic Settings to register compositor-native custom shortcuts automatically. Rebinding or disabling them updates only Limusic-managed bindings in the COSMIC shortcut configuration; existing desktop shortcuts are not replaced. Conflicting combinations must be changed in Limusic. The bindings invoke the installed executable (the AppImage itself when applicable), and work with the currently selected local or DLNA playback output. Like other desktop command bindings, a shortcut may launch Limusic if it is closed. Disable Global Hotkeys before uninstalling to remove its managed shortcuts.
