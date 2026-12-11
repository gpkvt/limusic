# Lyrics

Open the panel with the microphone button in the player bar, next to the queue
button. It takes the same side of the window as the queue, so opening one closes
the other.

Nine sources are asked in order: [Limusic Lyrics](https://limusic.app/lyrics/), Unison,
LyricsPlus, [Lrc.Red](https://lrc.red), [LRCLIB](https://lrclib.net), YouTube Music's own lyrics,
then Netease, QQ Music and Kugou. Synced lyrics from any of them beat plain
text from one higher up, and plain text is the fallback when nobody has a
synced version. Matching is keyed on the track's exact length, because popular
songs exist as several cuts and the wrong one drifts a few seconds out. Results
are cached locally, so replaying a track is instant.

The first four have per-word timings, which is what lets a line highlight word
by word as it's sung. Reorder the sources or switch any of them off in
**Settings ▸ Playback ▸ Lyrics sources**, and turn on **Prefer word-by-word
lyrics** there to have word timings win over line timings from a source above.
To pick another source for one song, click the source name under the lyrics.
Netease additionally supplies translations, shown under each line where it has
them.

Note that YouTube Music's lyrics are licensed per region and are missing
entirely in some countries. Where that's the case, the other sources do all the
work.

### Limusic Lyrics and the lyric editor

[Limusic Lyrics](https://limusic.app/lyrics/) is the project's own lyrics service, filed by video, so a lyric
is timed to the exact upload you're playing. It is filled by the people who use
the app.

To add a song, click the source name under its lyrics and pick **Sync these
lyrics**, or use **Settings ▸ Contributing ▸ Open the lyric editor**. Start from
the lyrics another source already found, paste the text (pasted LRC or TTML
keeps its timings), or open a TTML or LRC file. Then the song plays one line at
a time, on a loop and slowed down if you like, and you tap a key as each word
starts. Duets get a singer per line, each singer can be given a name that shows
above their part, and background vocals can be marked word by word. A preview
shows the result at full speed before you send it.

No account is needed: your first lyric makes an anonymous one. Link Discord or
GitHub in **Settings ▸ Contributing** to put your name on your lyrics. Depending
on the account, a lyric goes live at once or after a reviewer approves it.
Everyone can vote on a lyric or report it from the source picker, and the
lyrics credit their authors under the last line. Contributors earn points on
the [leaderboard](https://limusic.app/lyrics/).

[Documentation index](README.md) · [Project README](../README.md)
