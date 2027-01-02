# Launchyard reliability | current base f8fa774

Goal: accurate process status and logs, responsive controls across projects, safe edits.
Acceptance: a late status response cannot undo Start. Restart replaces the PID, Stop releases the listener. Editing build metadata keeps the running service. Switching projects keeps output isolated. Build errors are visible in Build output.
Design: keep project JSON and IPC command names compatible. Scope lifecycle locks to a project, validate edits before stopping affected processes, reconcile events with fresh snapshots. Preserve Windows process tree ownership. Rollback via previous app build using the same project JSON.
Risks: stale asynchronous replies, Docker partial availability, early child exits and interrupted output. Use disposable projects and browser fixtures only.

## Milestones
1. Verified reproduction: delayed runtime response showed Stopped after successful Start in browser with simulated IPC.
2. Verified: cargo test --lib passed 21 tests including real npm lifecycle in a path with spaces, port release, UTF-8, arguments, metadata edits. Docker daemon unavailable.
3. Verified with simulated IPC: a delayed snapshot no longer undoes Start; partial groups have Stop, build errors and project-specific output work. Windows call operator + environment path tests passed. Support named Docker start separately from Compose; inspect actual instances, never stop unrelated containers. No project-specific paths or command values.
4. Verified: 25 Rust tests, 3 frontend diagnostics tests, npm run check, Cargo check and Clippy with warnings denied. Real Docker CLI against an isolated simulated Engine covered Partial, Start, duplicate Start, container logs, Restart and Stop; unrelated container stayed running. Production Tauri release built. Browser with simulated IPC covered stale responses, partial Stop, multi-error display and dismissal, logs, commands, editor and branch selector, widths 900/1200/1440.
5. Reviewed status mapping, data compatibility, scoped container stop, error disclosure and final diff. No project-specific code or changes to registered data.

## Remaining verification
The local Docker Engine was unreachable. Live containers and the user's actual projects were not started. Native release window not automated. For local checks use an active Node version on PATH. No publishing requested.
