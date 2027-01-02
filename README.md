<div align="center">

<img src="./assets/docs/limusic-github-image.png" alt="Limusic Banner" width="100%">

# Limusic

**A native desktop YouTube Music client. Rust + Tauri, ad-free, no Electron.**

<p>
  <a href="https://github.com/gpkvt/limusic"><img alt="Fork" src="https://img.shields.io/badge/FORK-gpkvt%2Flimusic-1881cc?style=for-the-badge"></a>
  <a href="https://github.com/SimoHypers/limusic/releases/latest"><img alt="Upstream release" src="https://img.shields.io/github/v/release/SimoHypers/limusic?style=for-the-badge&label=UPSTREAM%20RELEASE"></a>
  <img alt="License" src="https://img.shields.io/github/license/gpkvt/limusic?style=for-the-badge">
</p>

Limusic talks directly to YouTube's internal API and plays audio through libmpv: no bundled browser
runtime, no backend server, no ads in the audio. It started as a desktop rebuild of the playback
engine behind [Metrolist](https://github.com/mostafaalagamy/Metrolist).

</div>

This repository is a fork of [SimoHypers/limusic](https://github.com/SimoHypers/limusic).
The [upstream website](https://limusic.app) and [upstream releases](https://github.com/SimoHypers/limusic/releases/latest)
describe the original project; published upstream binaries may not contain the fork-specific changes.

## Features

- Native desktop playback, gapless transitions, normalization, radio, music videos and podcasts.
- Local music library with M3U playlist import, metadata and folder artwork.
- DLNA speaker and group playback, FRITZ!Box media-server browsing and experimental autonomous playlist handoff.
- Synced lyrics, local karaoke, multiple accounts, playlists and shared listening.
- Last.fm and ListenBrainz scrobbling, Discord integration, desktop media controls and themes.

See [all features and screenshots](docs/features.md).

## Download and build

For upstream packages on Linux, Windows and macOS, see [download and installation](docs/installation.md).

To build and install this fork locally on Linux x86_64, first install the
[build prerequisites](docs/BUILD-PLATFORMS.md), then run:

```bash
git clone https://github.com/gpkvt/limusic.git
cd limusic
make
```

The Makefile builds an unsigned AppImage and atomically replaces the installed copy, retaining a
backup. `make` and `make install` fast-forward the fork first and restart Limusic afterwards. Use
`make replace` to install without stopping the running app, or `make appimage` to build without
installing. See the [local AppImage guide](docs/BUILD-PLATFORMS.md#local-appimage-rebuild-and-replacement-linux-x86_64)
and [other platform builds](docs/BUILD-PLATFORMS.md).

## Documentation

The [complete documentation index](docs/README.md) links to the user guides and developer documentation.

| Topic | Guide |
| --- | --- |
| Speakers, FRITZ!Box and autonomous playback | [DLNA output](docs/dlna-output.md) |
| Local files and playlists | [Local music import](docs/local-music-import.md) |
| Last.fm, ListenBrainz and Discord | [Scrobbling](docs/scrobbling.md) |
| Lyrics and vocal separation | [Lyrics](docs/lyrics.md) · [Karaoke](docs/karaoke.md) |
| Shared listening | [Listen Together](docs/listen-together.md) |
| Themes and sign-in | [Matugen](docs/MATUGEN.md) · [Sign-in sessions](docs/SIGN-IN-SESSIONS.md) |
| Development | [Architecture](docs/architecture.md) · [Platform builds](docs/BUILD-PLATFORMS.md) |

## Community and license

Report fork-specific issues in [this repository](https://github.com/gpkvt/limusic/issues).
See [contributing](CONTRIBUTING.md), [translations](docs/translations.md) and
[upstream community and support](docs/community.md) for the original project's Discord, Weblate,
support links and attribution.

Limusic is licensed under [GPL-3.0](LICENSE). See [third-party notices](THIRD-PARTY-NOTICES.md)
and the [disclaimer](docs/community.md#disclaimer). This project is not affiliated with YouTube or Google.
