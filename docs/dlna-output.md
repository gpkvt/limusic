# DLNA speakers

Select a discovered renderer in the device picker. A native multiroom group appears as its leader's advertised name. Refresh runs SSDP discovery; the description URL field provides a persistent fallback for networks where multicast discovery fails. Select This computer to return to the local player.

The desktop resolves music using its existing resolver and loopback audio proxy, then uses the system `ffmpeg` to prepare a bounded temporary CBR MP3 (192 kbit/s, stereo, 44.1 kHz). Only the selected renderer's IP may fetch the relay. The temporary file is removed after the relay reads it, and each track closes its listener before the next binds the port. No account credentials or upstream stream URLs are sent to the speaker.

Linux firewall example: allow UDP replies to port 1901 from the trusted LAN (any source port) and TCP port 8765 from the renderer(s). The app does not modify firewall rules. Environment overrides: `LIMUSIC_DLNA_INTERFACE` (LAN IPv4), `LIMUSIC_DLNA_SSDP_PORT`, `LIMUSIC_DLNA_RELAY_PORT`. Zero selects an ephemeral port. The host must stay online. Direct YouTube playback and playback with the computer shut down are not included.

This first integration supports finite tracks, local files, play/pause, seeking, volume, queue progression and repeat, with a conversion delay between tracks. It does not support gapless/crossfade, live/HLS, video, karaoke, tempo/pitch/reverb, or simultaneous Listen Together and DLNA. Return to the computer before handing off to linked devices. Some renderers may not implement pause, seek or volume; failures are reported rather than silently falling back to local playback. The speaker's volume is not automatically set to the computer's volume. Manual renderer locations are kept locally.

Build/test: `cargo test -p limusic-dlna --lib`, `cargo test -p limusic-app --lib`, and the ordinary Limusic desktop/UI build. Hardware-test switching outputs, skips, pause/resume, seeking, EOF/repeat, volume, group/ungroup and renderer disconnection before merging.
