# Launchyard

Launchyard is a local-first desktop project manager for running and monitoring development services.
Home shows the registered projects, their running services, and service errors.

## Architecture

```text
React UI
   ↓ Tauri IPC (`invoke()` and events)
Rust commands
   ↓
OS / Git / Docker / local processes
```

The application has no local HTTP backend. Project configuration is persisted as JSON at
`%APPDATA%/com.devdeck.desktop/projects.json` on Windows. Launchyard keeps this location so projects
registered before the rename are available on launch. Runtime process state and the latest 500 log
entries per service are held in Tauri-managed memory.

The Rust layer owns project persistence, process lifecycle, Windows process-tree cleanup, port
checks, Docker Compose handling, and status events. The Logs panel reads captured stdout/stderr
for local processes and tails Docker Compose container output for the selected service. Build,
Command, and Activity have their own views. External tools such as Node.js,
Git, and Docker are used only when a registered service requires them.

## Running services

- Start commands run as executables with arguments. On Windows, quoted paths,
  `& "$env:USERPROFILE\tools\server.exe" --watch` and `"%USERPROFILE%\tools\server.exe"`
  are supported. Only the executable prefix is expanded. Use the Command tab for shell pipelines.
- For `docker start db cache` or `docker container start db cache`, the containers must already
  exist. Launchyard checks Docker after the CLI exits. **Partial** means some are still running:
  Stop targets the running members, Restart retries the group. Named-container Stop does not
  remove containers. Docker Desktop or another Docker Engine must be reachable.
- `docker compose up api` targets that service. Explicit Stop on a whole-stack
  `docker compose up` uses `docker compose down`; Restart stops and starts the stack.
- Start all and Stop all report failures per service. Expand the error for technical details.
  For a process that exits unexpectedly, select Logs to see its actual stdout/stderr.

Project actions also include Git Pull. Launchyard loads the local branches, marks the current branch,
and runs `git pull --no-edit origin <branch>` through a Rust command. Each service has an optional
Docker build command; when it is empty, Launchyard derives `docker compose build <service>` from the
service's Compose start command. Custom commands can also be used for Docker workflows such as
`docker build`.

## Development

```text
npm install
npm run tauri:dev
```

The Vite development server is started automatically for the Tauri window. No Express server,
localhost API port, or second terminal is required.

## Checks

```text
npm run typecheck
npm run lint
npm test
npm run build
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml
cargo check --manifest-path apps/desktop/src-tauri/Cargo.toml
cargo clippy --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets --all-features -- -D warnings
```

Use Node 22.13+ or Node 24 for the TypeScript tests. The process lifecycle test also requires
working Node and npm executables on PATH.

## Production

```text
npm run tauri:build
```

The resulting desktop application contains the React UI and Rust command layer. It does not
require Node.js or an Express process at runtime; only intentionally managed developer tools
need to be installed on the machine.
