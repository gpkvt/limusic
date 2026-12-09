# DLNA speakers

Select a discovered renderer in the device picker. A native multiroom group appears as its leader's advertised name. Refresh runs SSDP discovery; the picker retries every 15 seconds while open (unless a manual URL is being entered). On Linux discovery uses active physical LAN interfaces and non-container bridges rather than the VPN/default multicast route. Explicit interface overrides are available for other setups; other platforms retain default-route discovery. Previously confirmed description URLs (up to 16) and manual entries are checked directly even if SSDP is silent; automatic entries must still match their original UDN. Only freshly responding devices are listed. A renderer with its DLNA service disabled or stopped cannot be discovered by these methods. Select This computer to return to the local player.

The desktop resolves music using its existing resolver and loopback audio proxy, then uses the system `ffmpeg` to prepare a bounded temporary CBR MP3 (192 kbit/s, stereo, 44.1 kHz). Only the selected renderer's IP may fetch the relay. The temporary file is removed after the relay reads it, and each track closes its listener before the next binds the port. No account credentials or upstream stream URLs are sent to the speaker.

Linux firewall example: allow UDP replies to port 1901 from the trusted LAN (any source port) and TCP port 8765 from the renderer(s). The app does not modify firewall rules. Environment overrides: `LIMUSIC_DLNA_INTERFACE` (LAN IPv4), `LIMUSIC_DLNA_SSDP_PORT`, `LIMUSIC_DLNA_RELAY_PORT`, `LIMUSIC_DLNA_VERBOSE=1` (packet and endpoint diagnostics in terminal). Scan summaries are always logged. Zero selects an ephemeral port. The host must stay online. Direct YouTube playback and playback with the computer shut down are not included.

This first integration supports finite tracks, local files, play/pause, seeking, volume, queue progression and repeat, with a conversion delay between tracks. It does not support gapless/crossfade, live/HLS, video, karaoke, tempo/pitch/reverb, or simultaneous Listen Together and DLNA. Return to the computer before handing off to linked devices. Some renderers may not implement pause, seek or volume; failures are reported rather than silently falling back to local playback. The speaker's volume is not automatically set to the computer's volume. Manual renderer locations are kept locally.

Build/test: `cargo test -p limusic-dlna --lib`, `cargo test -p limusic-app --lib`, and the ordinary Limusic desktop/UI build. Hardware-test switching outputs, skips, pause/resume, seeking, EOF/repeat, volume, group/ungroup and renderer disconnection before merging.

## Playback and group discovery diagnostics

Linux also checks the Libratone description endpoint (TCP 49152) on up to 16 already-contacted ARP neighbours per selected LAN interface, without scanning the subnet. It lists only validated MediaRenderer descriptions from Libratone; the native group name must come from the speaker. If the leader's DLNA service is stopped or refuses connections, Limusic cannot restore or emulate the group. No group membership is changed.

The Linux AppImage uses the host `/usr/bin/ffmpeg` when present, without AppImage library overrides. On explicit SOAP rejection the player can retry with standard MP3 DIDL-Lite metadata. Terminal logs identify MP3 preparation, relay listening address and HTTP requests/status, and Play acceptance; they exclude upstream media URLs and relay tokens. The selected speaker IP remains the only authorized relay client.

Before starting a track, Limusic revalidates the selected renderer's description and service URLs against its UDN. Idle selections follow newly discovered endpoints for the same UDN; active relays are never retargeted mid-track. If regrouping creates a different UDN, refresh and select the new group. DLNA connection errors retain their LAN-specific operation instead of being presented as YouTube connectivity failures.

Startup resume waits until the renderer reports PLAYING and owns the current relay URI. UPnP Seek error 701 is retried within an eight-second total readiness budget. A renderer that still cannot seek continues playing, with a single notice rather than a warning on the initial transient failure. The app does not seek a stream owned by another controller.

## Experimental QPlay queue API

Libratone hardware tests confirmed the QPlay JSON queue schema and sequence SetAVTransportURI, SetTracksInfo (StartingIndex=-1, NextIndex=-1), Seek TRACK_NR 1, Play. Automatic advancement worked on three local MP3s; grouped audible playback was confirmed with Links as leader. One earlier attempt lost the group endpoint; the cause is unresolved. HTTP Internet radio works without a notebook relay; HTTPS radio and a finite HTTPS MP3 both failed at track selection (710), while ordinary DLNA rejected HTTPS (716). YouTube Music currently resolves HTTPS Opus/WebM URLs with IP and token parameters, so autonomous YouTube playback is not supported.

The Rust crate now exposes opt-in QPlay discovery and queue submission and a bounded multi-file MP3 relay (128 MiB aggregate, selected renderer IP only). The experimental example uses explicit stopped-queue replacement, verifies insertion/selection, and never sends Next to advance the queue. It is not wired into the desktop device picker or queue monitor yet; the existing desktop DLNA path remains the default. No automatic fallback from a partially submitted native queue is attempted. If a group endpoint changes, rediscover before retrying. The relay mode requires the notebook to stay online. HTTP mode hands over media and exits; only use resources that may be transmitted without TLS. No credentials or signed YouTube URLs should be submitted.

```sh
cargo test -p limusic-dlna --lib
cargo run -p limusic-dlna --example qplay -- http http://192.168.42.131:49152/description.xml 0 http://ice5.somafm.com/groovesalad-128-mp3
cargo run -p limusic-dlna --example qplay -- relay http://192.168.42.131:49152/description.xml 12 /tmp/track1.mp3 12 /tmp/track2.mp3
```

Close Limusic and stop playback first. The HTTP example leaves the radio playing; stop it with the speaker's normal controls. Relay mode uses prepared MP3s only and stops its owned queue on exit where possible. No FRITZ!Box is required. Rust implementation has not yet been compiled or hardware-tested; the sequence itself was validated using the Python experiments.
