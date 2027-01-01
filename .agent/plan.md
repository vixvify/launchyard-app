# Launchyard reliability | feature/launchyard-overhaul, base 4260ee3

Goal: accurate process status and logs, responsive controls across projects, safe edits.
Acceptance: a late status response cannot undo Start. Restart replaces the PID, Stop releases the listener. Editing build metadata keeps the running service. Switching projects keeps output isolated. Build errors are visible in Build output.
Design: keep project JSON and IPC command names compatible. Scope lifecycle locks to a project, validate edits before stopping affected processes, reconcile events with fresh snapshots. Preserve Windows process tree ownership. Rollback via previous app build using the same project JSON.
Risks: stale asynchronous replies, Docker partial availability, early child exits and interrupted output. Use disposable projects and browser fixtures only.

## Milestones
1. Verified reproduction: delayed runtime response showed Stopped after successful Start in browser with simulated IPC.
2. Verified: cargo test --lib passed 21 tests including real npm lifecycle in a path with spaces, port release, UTF-8, arguments, metadata edits. Docker daemon unavailable.
3. In progress: UI reconciliation, logs and command state.
4. Pending: Windows process smoke, UI interactions, npm checks, Cargo tests, Clippy, release build.
5. Pending: review including untracked files.

## Resume
L3. Next: rerun the delayed snapshot test and verify per-project output after switching. Main paths are desktop Rust services/commands, React App and Workspace. Browser harness in ignored build output. No publication requested.
