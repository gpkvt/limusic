# DLNA speakers

The device picker also discovers UPnP media servers such as AVM FRITZ!Mediaserver. Select a DLNA speaker, open a media server under **DLNA media servers**, and choose an audio track. The speaker fetches the file directly from the server and can continue after Limusic closes. The speaker must support the file's audio format. Limusic offers the next audio track on the current browse page via `SetNextAVTransportURI` when available. That command queues one track on compatible speakers.

Select a discovered renderer in the device picker. A native multiroom group appears as its leader's advertised name. Refresh runs SSDP discovery. Picker instances share the same in-flight scan and results; automatic scans are spaced at least 30 seconds apart. A populated list stays visible while refreshing; an empty list is retried while the picker is open unless the group mixer is expanded. Concurrent backend callers reuse a freshly validated result for up to five seconds. Description requests have a three-second timeout, so slow or unavailable endpoints no longer prolong discovery by the previous 12-second request timeout. On Linux discovery uses active physical LAN interfaces and non-container bridges rather than the VPN/default multicast route. Explicit interface overrides are available for other setups; other platforms retain default-route discovery. Previously confirmed description URLs (up to 16) and legacy manual entries are checked directly even if SSDP is silent; automatic entries must still match their original UDN. Only freshly responding devices are listed. A renderer with its DLNA service disabled or stopped cannot be discovered by these methods. Select This computer to return to the local player.

The desktop resolves music using its existing resolver and loopback audio proxy, then uses the system `ffmpeg` to prepare a bounded temporary CBR MP3 (192 kbit/s, stereo, 44.1 kHz). Only the selected renderer's IP may fetch the relay. The temporary file is removed after the relay reads it, and each track closes its listener before the next binds the port. No account credentials or upstream stream URLs are sent to the speaker.

Linux firewall example: allow UDP replies to port 1901 from the trusted LAN (any source port) and TCP port 8765 from the renderer(s). The app does not modify firewall rules. Environment overrides: `LIMUSIC_DLNA_INTERFACE` (LAN IPv4), `LIMUSIC_DLNA_SSDP_PORT`, `LIMUSIC_DLNA_RELAY_PORT`, `LIMUSIC_DLNA_VERBOSE=1` (packet and endpoint diagnostics in terminal). Scan summaries are always logged. Zero selects an ephemeral port. The host must stay online. Direct YouTube playback and playback with the computer shut down are not included.

This first integration supports finite tracks, local files, play/pause, seeking, volume, queue progression and repeat, with a conversion delay between tracks. It does not support gapless/crossfade, live/HLS, video, karaoke, tempo/pitch/reverb, or simultaneous Listen Together and DLNA. Return to the computer before handing off to linked devices. Some renderers may not implement pause, seek or volume; failures are reported rather than silently falling back to local playback. The speaker's volume is not automatically set to the computer's volume. Manual renderer locations are kept locally.

Build/test: `cargo test -p limusic-dlna --lib`, `cargo test -p limusic-app --lib`, and the ordinary Limusic desktop/UI build. Hardware-test switching outputs, skips, pause/resume, seeking, EOF/repeat, volume, group/ungroup and renderer disconnection before merging.

## Reconnect on startup

Limusic remembers the last successfully selected DLNA speaker or advertised group and reconnects when it starts. It validates the saved renderer's UDN at its last known LAN description URL, then tries discovery if the address has changed. Reconnection does not start, stop or replace audio on the speaker. The existing opt-in playback-on-start setting can start the restored queue only when the remembered speaker is reachable and reported idle; if it is unavailable or already playing, autoplay is skipped. Explicit playback or device selection takes precedence over startup reconnection. Selecting This computer clears the remembered remote output. An unavailable speaker is remembered for the next launch; this is a bounded startup attempt, not continuous reconnection.

## System volume keys (Linux)

Enable **Settings → Devices → Synchronize system volume** to forward changes to the default system audio output to the selected DLNA renderer. Prefers the host `wpctl` executable (WirePlumber), falling back to `pactl` (Ubuntu/Pop!_OS package `pulseaudio-utils`) for PulseAudio systems.

The feature is off by default. On activation the current speaker volume is copied to the system output, without changing the speaker. Changes on either side are mirrored as absolute percentages (0–100%), with local changes taking priority if both sides change simultaneously. Mute uses RenderingControl GetMute/SetMute where available, or zero volume and restoration on unmute otherwise. A local volume above 100% is normalized during mirroring. The selected speaker and system volume will match; other local applications sharing the default audio output also follow this system volume.

Local volume is sampled on audio-server events and at least once per second; reverse synchronization reads RenderingControl volume/mute at most once per three seconds, avoiding startup, active loads and busy transport locks. No playback commands or changes to local audio routing are introduced. On switching output, disabling the feature or orderly shutdown, the original volume and mute state are restored on a best-effort basis if the same default audio output is still identifiable. If the default sink changes, the new sink establishes its own baseline; the old disconnected/non-default sink is not modified. A crash or forced termination cannot guarantee restoration. Detached autonomous playback is not controlled by this feature.

## Individual Libratone group volumes (experimental)

Select a Libratone group (advertised as `LINK …`) and open the device picker and expand the selected group row. The mixer reads the physical group leader's name and volume using the local Libratone UDP protocol. Member discovery starts in the background when the selected group is restored at startup or a new group is selected, even with the picker closed. Picker instances share the result; opening the mixer reuses a recent scan or refreshes it if it is older than two minutes or failed. Moving a volume slider previews the requested value immediately; releasing it queues the write. Only one physical-speaker write runs at a time, and rapid changes retain only the latest pending value per speaker. Each affected row shows Applying until its write finishes; the sliders stay usable. The final value is the speaker's verified readback, or the last confirmed value with an error on failure. Discovery and volume writes do not overlap. The manual Refresh volumes action remains available. The mixer listens for Libratone device announcements on UDP 1800 (multicast 239.255.255.250 and LAN broadcast) for twelve seconds and adds physical speakers advertising the leader's exact full ZoneID, regardless of announcement order, even if they do not advertise DLNA. Every matching announcement is displayed. The serial number and volume must be verified before its control is enabled. Failed discovery and per-speaker requests are shown in the mixer rather than silently hiding devices. Manual IP entry is no longer available. Automatic discovery depends on firmware announcements and is not an authoritative membership query. Refresh reads their actual volume; no background volume polling is introduced.

Volume writes use the physical device's serial-number identity and revalidate the advertised group and selected LAN interface before sending only the vendor volume command. They read back the reported volume rather than optimistically claiming success. No transport, mute, grouping, or ungrouping commands are sent. The existing main volume slider continues to control the selected DLNA output as before. If the speaker doesn't respond, its individual control is unavailable; the group playback path is unaffected.

The protocol framing, name, serial number and volume commands are documented by the independent [python_libratone_zipp project](https://github.com/Chouffy/python_libratone_zipp). No external library or daemon is needed. Automatic group discovery additionally needs incoming UDP 1800 on the selected LAN interface. The mixer needs LAN UDP access to port 7777 on the physical speakers and replies to local UDP 7778 and notifications to UDP 3333 (acknowledged on speaker UDP 3334); it does not change firewall rules. Discovery and individual volume reads have been verified with three grouped Zipp speakers after allowing the incoming LAN ports below. Individual volume writes on grouped hardware still require validation.

For UFW, allow incoming UDP 1800 (announcements), 7778 (responses), and 3333 (notifications) from your trusted speaker subnet on the actual LAN interface. For example, replace the example interface and subnet with your own:

```sh
sudo ufw allow in on wlan0 from 192.168.1.0/24 to any port 1800 proto udp
sudo ufw allow in on wlan0 from 192.168.1.0/24 to any port 7778 proto udp
sudo ufw allow in on wlan0 from 192.168.1.0/24 to any port 3333 proto udp
```

Keep the firewall enabled; do not expose these ports to the internet. Check rule ordering if an earlier deny rule matches. A packet capture may see announcements that the firewall prevents the application from receiving. If only the leader appears, check UDP 1800; if individual speakers time out, check UDP 7778 and 3333 for every group member. The normal DLNA relay and discovery rules above remain separate.

## Playback and group discovery diagnostics

Before sending the initial Play command, Limusic waits up to four seconds for the renderer to adopt the loaded relay URI and leave its transport transition. Two consecutive readiness samples 350 ms apart must confirm the new URI and a ready non-playing state before Limusic sends Play. This gives firmware that starts asynchronously after SetAVTransportURI an opportunity to do so without receiving a second start command. If the renderer already reports PLAYING for that URI, Limusic immediately skips the redundant command. Transitioning states or a different URI reset the readiness count. Startup logs include the observed state, URI-ownership match, and each actual Play command without logging the relay URL. If Play explicitly fails with UPnP error 701 (transition not available), Limusic checks readiness again and retries at most once without reloading the resource. A failed Stop response is reconciled with fresh transport state and URI; an already idle renderer or a different nonempty URI does not block the next track. A lost URI-load or Play response can also be reconciled by positive readback, instead of tearing down a stream the speaker already accepted. A foreign URI or an unconfirmed transport state is not treated as permission to send Play. After an accepted relay Play, transient STOPPED/PAUSED samples are ignored during the first eight seconds, unless consecutive stop samples confirm genuine EOF. After the grace period, a confirmed unexpected stop may trigger one Play attempt on the existing relay, only when Limusic still intends to play and fresh readback confirms the same URI is idle. No new URI, MP3 conversion or play/scrobble session is created. If the renderer resumes from an earlier position, Limusic may seek to the previous position after verifying playback and ownership. External pauses, foreign URI ownership, missing URI ownership without a confirmed connection outage, and further stops after the recovery attempt are not automatically restarted. A physical Stop that retains Limusic's URI is indistinguishable from an unexpected interruption; use Limusic's Pause to suppress automatic recovery. Initial load failures can still use the existing bounded retry. This does not change native FRITZ!Box playback. With `LIMUSIC_DLNA_VERBOSE=1`, relay logs include validated HTTP byte ranges and response sizes (not the secret URL), while relay load and Play logs identify the playback generation. This helps distinguish a renderer's own HTTP reconnection from a second desktop command.


If DLNA control disappears during an actively playing relay track, three consecutive failed status polls mark the speaker disconnected. Limusic retains the current in-memory MP3 relay and attempts to reconnect with exponential delays (2–30 seconds between attempts). After validating the same renderer UDN and IP, it checks AVTransport ownership: an already-playing Limusic URI is left untouched, a stopped owned URI is played again, and an empty idle renderer can be reloaded with the existing relay URL. Where the renderer restarted at zero, Limusic attempts a seek back to the last observed position after confirming playback. The original MP3 is not reconverted, and the same track/play session is retained. An external stream or pause is never overridden. User pause, output switch and track change cancel the restart. A changed speaker address or identity cannot reuse the old IP-restricted relay and requires selecting the output again. This reconnection mechanism applies to desktop relayed playback, not native media-server queues.

Linux also checks the Libratone description endpoint (TCP 49152) on up to 16 already-contacted ARP neighbours per selected LAN interface, without scanning the subnet. In parallel with SSDP it also listens for native Libratone announcements (UDP 1800, multicast and LAN broadcast) during the five-second discovery window. Up to 16 announced addresses per interface are checked even if they are absent from ARP or have no ZoneID. Only a fresh, validated Libratone MediaRenderer is added; grouped speakers without their own renderer are not offered as independent playback destinations. Allow incoming LAN UDP 1800 if needed; discovery does not modify firewall rules. It lists only validated MediaRenderer descriptions from Libratone; the native group name must come from the speaker. If the leader's DLNA service is stopped or refuses connections, Limusic cannot restore or emulate the group. No group membership is changed.

The Linux AppImage uses the host `/usr/bin/ffmpeg` when present, without AppImage library overrides. On explicit SOAP rejection the player can retry with standard MP3 DIDL-Lite metadata. Terminal logs identify MP3 preparation, the relay listening address and Play acceptance. Per-request relay logging, rejected connections and HTTP errors are available with LIMUSIC_DLNA_VERBOSE=1, rather than performing synchronous logging during normal audio delivery. The relay reaps finished HTTP connections before enforcing its existing eight-connection limit and enables TCP_NODELAY. It continues serving a complete in-memory MP3, with the existing byte-range and renderer-IP restrictions. Logs exclude upstream media URLs and relay tokens. The selected speaker IP remains the only authorized relay client.

Before starting a track, Limusic revalidates the selected renderer's description and service URLs against its UDN. Idle selections follow newly discovered endpoints for the same UDN; active relays are never retargeted mid-track. If regrouping creates a different UDN, refresh and select the new group. DLNA connection errors retain their LAN-specific operation instead of being presented as YouTube connectivity failures.

Startup resume waits until the renderer reports PLAYING and owns the current relay URI. UPnP Seek error 701 is retried within an eight-second total readiness budget. A renderer that still cannot seek continues playing, with a single notice rather than a warning on the initial transient failure. The app does not seek a stream owned by another controller.

## Experimental autonomous playback (standalone helper)

Standard DLNA `SetAVTransportURI` plus `Play` can hand an ordinary HTTP audio URL to a renderer, then exit without polling or stopping it. This was confirmed on a grouped Libratone. The corresponding HTTPS radio URL was rejected with UPnP error 716. No QPlay is needed.

```sh
cargo run -p limusic-dlna --bin limusic-dlna-autonomous -- \
    http http://192.168.1.50:49152/description.xml \
    http://ice5.somafm.com/groovesalad-128-mp3
```

Use a public, credential-free HTTP audio URL, not a signed YouTube URL. The renderer fetches it independently. This command deliberately replaces the selected renderer's playback; stop it with the speaker's normal controls.

For a finite local playlist, the standalone helper converts 1–64 local audio files in order with system FFmpeg into one continuous 192 kbit/s MP3. It serves that single resource through the existing renderer-IP-restricted, random-path relay. The helper sends only the initial standard DLNA load/play commands; no per-track commands, polling, or QPlay are used. Output is bounded to 128 MiB and preparation to ten minutes.

```sh
cargo run -p limusic-dlna --bin limusic-dlna-autonomous -- \
    playlist http://192.168.1.50:49152/description.xml 8765 \
    /path/to/first.flac /path/to/second.mp3 /path/to/third.webm
```

Run the helper on a reachable always-on LAN host with the audio files available there if the notebook needs to shut down. The relay host must remain online. It needs no running Limusic desktop or account login. Ctrl+C/SIGTERM attempts to stop only its own URI and closes the relay. The relay remains available after playback ends until terminated. Individual tracks are not exposed as native queue entries; skip, per-track metadata, editing, repeat and desktop queue handoff are not implemented. This does not bypass HTTPS restrictions or implement autonomous YouTube Music streaming. Direct HTTP radio was hardware-confirmed; the new multi-track helper requires compilation and hardware validation.

```sh
cargo test -p limusic-dlna --all-targets
```

## Desktop autonomous playback (Linux, experimental, opt-in)

In the device picker, choose a queue size (1–64, default 10) and select **Play autonomously on** the desired DLNA speaker. This is separate from selecting a normal DLNA output. Limusic stops the current desktop playback and prepares a snapshot beginning at the start of the current track, followed by up to the requested number of queued tracks, in the current order. It uses the existing resolver, audio proxy and host FFmpeg, so finite YouTube Music tracks, uploads and local files can be prepared. If any track fails, the handoff is not started. The combined MP3 is limited to 128 MiB (about 93 minutes at 192 kbit/s); choose fewer tracks if needed.

A separate invocation of the same installed executable serves the prepared MP3 through the existing protected relay. It uses its own private, per-user state directory and kernel-released worker lease. The normal desktop is marked paused and does not own the independent stream, so quitting it does not stop playback. For an AppImage the worker is launched through the original AppImage file, rather than the desktop's temporary mount. The worker exits when playback stops, another controller takes over, the speaker disconnects repeatedly or twelve hours elapse. It never advances tracks using SOAP commands. The device picker exposes **Stop autonomous playback**, including after reopening the desktop. Selecting a normal DLNA output stops the worker first to release its relay port.

This is a finite snapshot, not an interactive native queue. Playback always starts from the beginning of the current track; later edits, shuffle changes, repeats, autoplay, skip, per-track metadata, scrobbling and desktop playback controls do not apply to the snapshot. Preparing several tracks may take time. The computer serving the stream must stay powered on and reachable; suspend or shutdown interrupts playback. No credentials or upstream media URLs leave the desktop, and the worker removes the prepared MP3 after loading it into memory. No QPlay is involved. Normal DLNA stays the default. Windows and macOS retain ordinary DLNA only.

Validate on Linux with `cargo test -p limusic-app --lib dlna_autonomous`, `cargo check -p limusic-app`, and `pnpm check` in `ui/`. On hardware, choose three short local tracks, wait for the worker to report PLAYING, quit (not just minimize) the desktop, verify the second and third track play, reopen and stop; repeat with finite YouTube Music tracks. Verify failed preparation, cancellation, ownership change, repeated handoff and ordinary DLNA after stopping. The standalone helper remains available for a separate always-on host.

## Standard DLNA queue transitions

Ordinary DLNA now prepares at most one upcoming non-local track in the background (bounded private temporary MP3). A completed preparation is reused only for the matching next playback generation and video ID; normal resolving and error handling remain in place. A rapid skip or queue edit no longer silently drops preparation when a previous worker is busy: the new request waits for the single worker and rechecks the playback generation and current queue before converting. Local files are prepared on demand. Description and SOAP requests explicitly send `Connection: close`; the shared LAN control client does not retain idle TCP connections. This matches successful curl requests on older Libratone firmware where the standalone helper experienced response-body timeouts. The no-proxy, no-redirect and timeout policies remain in force. The standalone helper identifies description, SetAVTransportURI and Play failures separately. This compatibility change does not establish that persistent connections caused audio buffering; hardware validation is required. Renderer identity validation and startup readiness checks are unchanged. The ordinary relay monitor waits two seconds between polls (native polling is unchanged) to reduce background SOAP traffic on older speakers. The monitor bounds essential transport state and URI reads to two seconds, then allows up to 700 ms for optional position information without discarding the essential result; it tolerates missing position samples and requires two consecutive STOPPED or foreign-URI observations. Repeated control failures leave the relay available rather than cutting audio that the speaker might still be reading. Explicit stop/output change still releases the relay. The near-EOF tolerance is six seconds; transitional playhead resets are ignored and a confirmed earlier owned stop is eligible for the single recovery attempt described above. If recovery is unavailable or exhausted, the user can resume manually. These changes do not guarantee gapless playback or fix speaker firmware/network failures.

## Native server playlist handoff (experimental QPlay)

Select a speaker or native group advertising QPlay, browse the FRITZ!Box media server, open a playlist containing audio tracks, and choose **Play playlist autonomously**. Limusic resolves every page of the selected container in server order (including duplicates), validates all HTTP resources against the media server address and checks speaker capacity before replacing playback. It sends the complete queue to the speaker using QPlay. No MP3 relay, conversion, background process, or desktop queue polling is used. The media server must remain online. The selected speaker/group must support the original audio formats and native queue advancement. Playlists are limited to 200 tracks, the renderer's advertised capacity, and the bounded metadata request; over-limit, mixed folders, unsupported entries, incomplete pages and partial queue acceptance are errors, never silently truncated. This supports playlists exposed as ContentDirectory containers, not raw M3U/PLS resources. Single-track handoff and the desktop autonomous relay remain separate. The native queue is independent of Limusic's playback controls; stop it with the speaker controls or replace it explicitly. QPlay HTTP playback was previously tested; this full server playlist and group advancement need hardware verification. Test a playlist crossing a 32-item page, duplicate tracks, unsupported codecs, capacity rejection and three short tracks on both an individual speaker and a group; quit Limusic and suspend the computer during playback, verifying transitions through the final track.


## Network playlists in the library

Open **Library → DLNA**, choose a media server, and browse its playlist folders.
The server browser starts with a full-list request (RequestedCount=0), falling
back to 100 and then 25 entries if necessary. It uses the actual number returned
as the starting offset for subsequent 25-entry requests, even if the server
reports that all matches were returned. Each batch appears immediately; caching
continues until an empty response, an error, or a pause. Scroll loading and
Load more remain available. Search filters loaded entries immediately and can
resume sequential paging; it is not recursive across folders.

Folder listings are saved persistently in a versioned, bounded webview cache
(up to 128 folders and approximately 4 MiB). Previously saved folders and
servers remain browsable and searchable before discovery finishes or when
offline. Opened folders automatically fill their cache; each successful page is
saved, including its continuation cursor. Refresh folder fetches a fresh
listing, replacing the prior cache only after a successful complete scan;
on a failed refresh the previous snapshot is restored. Cached listings may
be stale; use Refresh folder after changing playlists on the server. Audio
and track URLs are not cached, and native playback always re-resolves the
selected playlist on the live server.
Request full listing also remains available manually. A larger response must
contain all previously observed folder IDs; inconsistent responses keep the
existing listing. An identical full-list result can reopen a completed cursor
to probe beyond the server's reported total. The existing SOAP response size
and timeout bounds still apply.
Browse diagnostics show requested offset/count, returned/total counts, supported
folders/tracks and filtered entries. Paging advances by NumberReturned rather
than trusting TotalMatches, probes after short pages and stops on a confirmed
empty page. Repeated pages and premature empty pages are reported instead of
silently truncating the listing. This tolerance is confined to browsing, not
native playback validation. When Browse ends at 25 playlist folders, Limusic
tries the optional UPnP ContentDirectory Search operation once. The Search
server for playlists button can retry manually after Browse finishes. Search
uses a separate 25-entry cursor and a 32-page bound per criterion, first
looking for playlistContainer descendants and, in an identified playlist
directory, also generic direct-child containers. It appends only new folder
IDs and caches them without changing Browse counts or the playback queue.
Servers that reject Search, or expose the same index via Search and Browse,
may still return only 25 entries. The diagnostics report Search response counts
and faults; ordinary browsing and cached results remain usable.
Containers advertised
as playlists, or inside a Playlists/Wiedergabelisten folder, use the standard
playlist cards. Other folders remain navigable; a folder containing tracks can
be opened as a playlist. Raw M3U/PLS resources are not supported.

The existing playlist route provides the header, track search, sort, play,
shuffle-at-start and individual track selection. The speaker must advertise
QPlay. Before handing over, Limusic re-resolves all server entries and validates
the requested order, preserves duplicates, and checks native queue capacity
(up to 200 tracks). The normal player bar, queue, now-playing and mini-player
views display the actual speaker queue; media keys and transport commands
control the speaker. Queue status is polled in Rust, independent of popup
visibility. The speaker advances on its own; closing Limusic does not stop it.

Native queues are read-only after handoff: editing, autoplay, repeat and
in-place shuffle are not supported. Selecting another output detaches the
remote view without stopping the native queue. The desktop queue is preserved.
The view is session-local and does not reconnect after an application restart.
Native playback is scrobbled to connected Last.fm and ListenBrainz accounts
while Limusic can observe the speaker, using the existing scrobbling settings
and confirmed listening time. See [Scrobbling](scrobbling.md).
The UI shows server title, artist, album, duration and advertised artwork.
Playlist cards lazily resolve their container image or a track image from the
first page. Track artwork is cached when the playlist is opened, with a bounded
best-effort download window; the standard player, queue and track rows use those
same local files. Only same-server JPEG, PNG and WebP resources up to 2 MiB are
accepted, with no redirects or proxy. If the server provides no usable image,
Limusic samples the first three MP3/FLAC tracks using bounded HTTP Range requests
(up to 1 MiB per track, even if Range is ignored) and caches the first embedded
ID3v2.3/v2.4 APIC or FLAC picture it can read. Artwork advertised by a parent folder listing is also considered. If no real
image can be retrieved or displayed, the playlist card and header use a
deterministic generated illustration rather than a blank tile. The playlist
header's artwork edit button opens the normal cover picker in artwork-only
mode. Custom JPEG/PNG covers take precedence, are stored locally by server and
folder ID, and are never uploaded to YouTube or written to the media server.
Unsupported tag layouts or oversized pictures can still require a custom cover.
Artwork is loaded lazily;
no full playlist audio download or external artwork lookup is performed.
Handoff does not fetch artwork or change the native queue payload. The same device picker is available
in the DLNA library and network playlist header, with the selected speaker
shared with the normal player. Seek and skip support depends on the renderer.

For servers exposing cover images as separate ContentDirectory image items, Limusic also searches for same-server `cover.jpg`/`folder.jpg` (including supported PNG and WebP variants), matching decoded resource directory paths. This optional index is bounded and cached for five minutes; advertised artwork takes precedence and embedded artwork remains a fallback. FRITZ!Box media URL profile prefixes are recognized without hardcoding the server address or storage name. Playlist labels omit redundant M3U/PLS extensions and appended folder labels; object IDs and server-reported track order are unchanged. Missing or incorrectly resolved server playlists cannot be reconstructed from artwork discovery.

### Recovered playlists

When a native playlist listing ends at the observed 25-entry cap, Limusic automatically tries audio-directory recovery, including when restoring an older cached listing. The **Recovered playlists** button is also available for other server layouts. Same-server audio paths are discovered by paginated ContentDirectory Search and grouped by decoded directory; duplicate resource paths are removed. A native card is replaced only if its name identifies one recovered directory; ambiguous or unmatched native containers remain accessible. The index is cached for 30 minutes and survives discovery of the same endpoint.

For FRITZ-style media URLs, opening a recovered directory tries its original same-name M3U/M3U8 via the observed HTTP audio service. Relative local filenames are resolved in that directory only. Original order and repeated entries are preserved. Previously unindexed MP3/M4A resources are validated with bounded HTTP requests before being exposed. Redirects, external paths, traversal, unsupported formats and oversized playlists are rejected. A confirmed missing M3U falls back to the indexed directory and is explicitly labelled as such; transient failures are not treated as missing files. Card artwork does not trigger M3U downloads. Unindexed formats or differently named playlist files may require other discovery mechanisms.

The library can display large playlists, but native speaker handoff still enforces the existing queue and payload limits. No SMB mount or write access is needed. The measured FRITZ!Box collection yielded 237 directory candidates and 237 of 238 byte-verified original playlist files after retry; this is a hardware observation, not a guarantee for other servers.

### Local media activity

The **Pause when other apps play media** setting applies only to playback on this computer. Local MPRIS/SMTC media activity never pauses, resumes, stops, or cancels a DLNA relay or native speaker session. Explicit playback controls remain available.

### Responsive transport controls

The desktop and mini player show an immediate loading spinner while a remote playback, seek, volume or handover command is outstanding. Pending feedback is counted across overlapping requests and is cleared on completion or failure; confirmed playback state still comes from the speaker. Background transport status reads yield to interactive commands rather than holding the renderer lock for their full timeout. In-flight transport writes are not cancelled or repeated. Track preparation, network latency and speaker firmware can still delay actual playback.

### Libratone firmware information

The device picker and the selected group's individual speaker mixer display the
installed firmware reported in existing Libratone UDP 1800 announcements
(`FWVersion`). This adds no queries, scans, or playback commands. Firmware is
optional and can be unknown if a speaker did not advertise it during discovery.
Refresh the device list or group mixer to collect fresh announcements.
Different firmware versions in a group are informational: different hardware
models may intentionally use different releases.

There is no verified public ZIPP update-status API in this implementation.
An installed version alone cannot establish update availability; Limusic does
not label speakers as up to date or promise an update is pending, compare
unrelated model versions, or install firmware. Check the official Libratone
app for available updates and see the [manufacturer's support page](https://libratone.shop/pages/support).
