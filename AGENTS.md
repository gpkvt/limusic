# Repository instructions

These instructions apply to maintenance of the Limusic fork repository under gpkvt. Preserve upstream conventions in CONTRIBUTING.md and do not modify upstream repositories. For fork-specific changes, target this repository's default branch via focused pull requests.

- Inspect current code, open PRs, applicable instructions and existing tests before changes. Complete authorized work without repeated approval; report actual results and blockers.
- Keep changes simple and maintainable; preserve unrelated behavior, existing account data and playback paths.
- Protect account sessions, authentication cookies, scrobbling credentials, local library paths and DLNA renderer/relay access. Do not use real accounts or devices in automated tests. Verify remote playback on actual hardware before claiming hardware success.
- Run `cargo fmt --all -- --check`, relevant Rust tests and `pnpm check` in `ui/`, following CONTRIBUTING.md and CI. Review the full diff, update relevant docs and add regression coverage when applicable. Never bypass required checks.

## Commands for gpkvt to run

When you ask gpkvt to run commands:

- Put all commands in one copyable `bash` code block, never in several.
- Start the block with `clear`, then `cd` into the local clone, `~/git/limusic`.
- Print a delimiter before each command, so that the log shows which output belongs to which command.
- If commands must run in several terminals, start them with `tmux` from the same block. Never ask gpkvt to open more terminals.

```bash
clear
cd ~/git/limusic
echo "=== STATUS ==="
git status --short
echo "=== PULL ==="
git pull --ff-only
echo "=== DONE ==="
```
