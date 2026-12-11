# Architecture overview

- A pure Rust crate speaks YouTube's InnerTube API, impersonating several
  official client identities and falling back between them when one fails.
- YouTube's stream URLs are protected by obfuscated JavaScript (the signature
  cipher and the `n` parameter) and by BotGuard attestation. Limusic runs that
  JavaScript where it expects to run, in a real webview, hidden, and never lets
  any of it touch the UI process.
- Audio goes through libmpv: gapless transitions, an on-disk cache, and
  loudness normalization from YouTube's own metadata.
- The UI is a SvelteKit SPA that only ever talks to the Rust core. It never
  contacts YouTube itself.

For more implementation details, see [sign-in sessions](SIGN-IN-SESSIONS.md), [UI performance](UI-PERFORMANCE.md), [UI performance complaints](UI-PERF-COMPLAINTS.md), and [platform builds](BUILD-PLATFORMS.md).

[Documentation index](README.md) · [Project README](../README.md)
