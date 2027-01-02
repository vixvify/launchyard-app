use crate::error::{AppError, AppResult, ServiceFailure};
use crate::models::{
    BuildResult, LogStream, PortStatus, ProjectCommandResult, ProjectRuntimeState, RuntimeMode,
    Service, ServiceLogEntry, ServiceRuntimeState, ServiceStatus, ServiceStatusEvent,
};
use crate::services::docker_service::DockerState;
use crate::services::{docker_service, port_service, process_tree, project_service};
use crate::state::{key, AppState, ManagedProcess};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

pub trait StatusSink: Clone + Send + 'static {
    fn publish(&self, event: ServiceStatusEvent);
}

impl StatusSink for AppHandle {
    fn publish(&self, event: ServiceStatusEvent) {
        let _ = self.emit("service:status", event);
    }
}

pub fn lock_operations(lock: &Mutex<()>) -> AppResult<std::sync::MutexGuard<'_, ()>> {
    lock.lock()
        .map_err(|_| AppError::Storage("Operation lock poisoned.".into()))
}

pub fn get_runtime(state: &AppState) -> AppResult<Vec<ProjectRuntimeState>> {
    let projects = project_service::get_projects(state)?;
    projects
        .iter()
        .map(|project| get_project_runtime(state, project.id.as_str()))
        .collect()
}

pub fn get_project_runtime(state: &AppState, project_id: &str) -> AppResult<ProjectRuntimeState> {
    let project = project_service::get_project(state, project_id)?;
    let mut services = std::collections::HashMap::new();
    for service in &project.services {
        let mut runtime = get_service_runtime(state, project_id, service);
        let is_transition = matches!(
            runtime.status,
            ServiceStatus::Starting | ServiceStatus::Stopping
        );
        if docker_service::is_managed(&service.command) && !is_transition {
            match resolve_working_directory(&project.path, service.cwd.as_deref())
                .and_then(|cwd| docker_service::status(&service.command, &cwd))
            {
                Ok(active @ (DockerState::Running | DockerState::Partial)) => {
                    runtime = runtime_state(service, ServiceStatus::Running, RuntimeMode::Docker);
                    if active == DockerState::Partial {
                        runtime.status = ServiceStatus::Partial;
                        runtime.error = Some("Only some requested containers are running.".into());
                    }
                    runtime.port_status = port_status(service.port).unwrap_or(None);
                }
                Ok(DockerState::Stopped) => {
                    if runtime.status != ServiceStatus::Error {
                        runtime =
                            runtime_state(service, ServiceStatus::Stopped, RuntimeMode::Docker);
                    }
                }
                Err(error) => {
                    runtime = runtime_state(service, ServiceStatus::Error, RuntimeMode::Docker);
                    runtime.error = Some(error.reason());
                }
            }
        } else if runtime.status == ServiceStatus::Running {
            runtime.port_status = port_status(service.port).unwrap_or(None);
        }
        services.insert(service.id.clone(), runtime);
    }
    let statuses = services
        .values()
        .map(|service| &service.status)
        .collect::<Vec<_>>();
    let status = if statuses
        .iter()
        .any(|value| matches!(value, ServiceStatus::Error))
    {
        ServiceStatus::Error
    } else if statuses.contains(&&ServiceStatus::Partial) {
        ServiceStatus::Partial
    } else if statuses
        .iter()
        .any(|value| matches!(value, ServiceStatus::Stopping))
    {
        ServiceStatus::Stopping
    } else if statuses
        .iter()
        .any(|value| matches!(value, ServiceStatus::Starting))
    {
        ServiceStatus::Starting
    } else if statuses
        .iter()
        .any(|value| matches!(value, ServiceStatus::Running))
    {
        ServiceStatus::Running
    } else {
        ServiceStatus::Stopped
    };
    Ok(ProjectRuntimeState {
        project_id: project.id,
        status,
        services,
    })
}

pub fn get_logs(
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<Vec<ServiceLogEntry>> {
    let project = project_service::get_project(state, project_id)?;
    let service = project
        .services
        .iter()
        .find(|service| service.id == service_id)
        .ok_or_else(|| AppError::ServiceNotFound(service_id.into()))?;
    if docker_service::is_managed(&service.command) {
        let cwd = resolve_working_directory(&project.path, service.cwd.as_deref())?;
        let outputs = docker_service::logs(&service.command, &cwd)?;
        return Ok(outputs
            .into_iter()
            .flat_map(|output| {
                [
                    (LogStream::Stdout, output.stdout),
                    (LogStream::Stderr, output.stderr),
                ]
            })
            .filter(|(_, bytes)| !bytes.is_empty())
            .map(|(stream, bytes)| {
                const MAX_BYTES: usize = 128 * 1024;
                ServiceLogEntry {
                    timestamp: chrono_like_timestamp(),
                    stream,
                    message: String::from_utf8_lossy(
                        &bytes[bytes.len().saturating_sub(MAX_BYTES)..],
                    )
                    .into_owned(),
                }
            })
            .collect());
    }
    let guard = state
        .inner
        .lock()
        .map_err(|_| AppError::Storage("State lock poisoned.".into()))?;
    Ok(guard
        .logs
        .get(&key(project_id, service_id))
        .cloned()
        .unwrap_or_default())
}

pub fn run_project_command(
    state: &AppState,
    project_id: &str,
    command: &str,
) -> AppResult<ProjectCommandResult> {
    let project = project_service::get_project(state, project_id)?;
    let cwd = resolve_working_directory(&project.path, None)?;
    let command_text = command.trim().to_string();
    if command_text.is_empty() {
        return Err(AppError::InvalidCommand("A command is required.".into()));
    }

    let output = spawn_shell_command(&command_text, &cwd)?;
    Ok(ProjectCommandResult {
        command: command_text,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        exit_code: output.status.code(),
        success: output.status.success(),
    })
}

pub fn start_project(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
) -> AppResult<ProjectRuntimeState> {
    let lock = state.project_lock(project_id)?;
    let _operation = lock_operations(&lock)?;
    let project = project_service::get_project(state, project_id)?;
    let mut failures = Vec::new();
    for service in &project.services {
        if let Err(error) = start_service_inner(app, state, project_id, &service.id) {
            failures.push(ServiceFailure {
                service: service.name.clone(),
                error,
            });
        }
    }
    finish_batch(failures)?;
    get_project_runtime(state, project_id)
}

pub fn stop_project(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
) -> AppResult<ProjectRuntimeState> {
    let lock = state.project_lock(project_id)?;
    let _operation = lock_operations(&lock)?;
    let project = project_service::get_project(state, project_id)?;
    let mut failures = Vec::new();
    for service in project.services.iter().rev() {
        if let Err(error) = stop_service_inner(app, state, project_id, &service.id, true) {
            failures.push(ServiceFailure {
                service: service.name.clone(),
                error,
            });
        }
    }
    finish_batch(failures)?;
    get_project_runtime(state, project_id)
}

// Editing configuration can only stop child processes owned by this app.
// Docker containers outlive the detached launcher and may be shared by other projects.
pub fn stop_for_edit(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    affected: &[&str],
) -> AppResult<()> {
    for service_id in affected {
        let managed = state
            .inner
            .lock()
            .map_err(|_| AppError::Storage("State lock poisoned.".into()))?
            .processes
            .contains_key(&key(project_id, service_id));
        if managed {
            stop_service_inner(app, state, project_id, service_id, false)?;
        }
    }
    Ok(())
}

pub fn clear_service_runtime(state: &AppState, project_id: &str, affected: &[&str]) {
    if let Ok(mut data) = state.inner.lock() {
        for service_id in affected {
            let service_key = key(project_id, service_id);
            data.runtime.remove(&service_key);
            data.logs.remove(&service_key);
            data.log_sessions.remove(&service_key);
            data.detected_ports.remove(&service_key);
        }
    }
}

fn finish_batch(failures: Vec<ServiceFailure>) -> AppResult<()> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::ServiceFailures(failures))
    }
}

pub fn stop_managed_processes(state: &AppState) {
    if let Ok(guard) = state.inner.lock() {
        let processes: Vec<_> = guard.processes.values().cloned().collect();
        drop(guard);
        for process in processes {
            let _ = terminate_process(&process);
        }
    }
}

pub fn start_service(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let lock = state.project_lock(project_id)?;
    let _operation = lock_operations(&lock)?;
    start_service_inner(app, state, project_id, service_id)
}

fn start_service_inner(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let project = project_service::get_project(state, project_id)?;
    let service = project
        .services
        .iter()
        .find(|service| service.id == service_id)
        .cloned()
        .ok_or_else(|| AppError::ServiceNotFound(service_id.into()))?;
    let service_key = key(project_id, service_id);
    let current = get_service_runtime(state, project_id, &service);
    if current.pid.is_some() {
        return Ok(current);
    }

    let is_docker = docker_service::is_managed(&service.command);
    let cwd =
        resolve_working_directory(&project.path, service.cwd.as_deref()).inspect_err(|error| {
            let mode = if is_docker {
                RuntimeMode::Docker
            } else {
                RuntimeMode::Process
            };
            let mut failed = runtime_state(&service, ServiceStatus::Error, mode);
            failed.error = Some(error.reason());
            set_runtime_state(app, state, project_id, failed);
        })?;
    if is_docker && !docker_service::targets_entire_project(&service.command) {
        match docker_service::status(&service.command, &cwd) {
            Ok(DockerState::Running) => {
                let mut running =
                    runtime_state(&service, ServiceStatus::Running, RuntimeMode::Docker);
                running.port_status = port_status(service.port)?;
                set_runtime_state(app, state, project_id, running.clone());
                return Ok(running);
            }
            Ok(DockerState::Stopped | DockerState::Partial) => {}
            Err(error) => {
                let failed = error.reason();
                let mut error_state =
                    runtime_state(&service, ServiceStatus::Error, RuntimeMode::Docker);
                error_state.error = Some(failed.clone());
                set_runtime_state(app, state, project_id, error_state);
                return Err(error);
            }
        }
    }

    if let Some(port) = service.port.filter(|_| !is_docker) {
        if let Err(error) = port_service::ensure_available(port) {
            let mut failed = runtime_state(&service, ServiceStatus::Error, RuntimeMode::Process);
            failed.port_status = Some(PortStatus::Occupied);
            failed.error = Some(error.reason());
            set_runtime_state(app, state, project_id, failed);
            return Err(error);
        }
    }

    if is_docker {
        let starting = runtime_state(&service, ServiceStatus::Starting, RuntimeMode::Docker);
        set_runtime_state(app, state, project_id, starting);
        let started = match docker_service::start(&service.command, &cwd)
            .and_then(|_| docker_service::status(&service.command, &cwd))
        {
            Ok(started) => started,
            Err(error) => {
                let mut failed = runtime_state(&service, ServiceStatus::Error, RuntimeMode::Docker);
                failed.error = Some(error.reason());
                set_runtime_state(app, state, project_id, failed);
                return Err(error);
            }
        };
        if started != DockerState::Running {
            let (status, message) = if started == DockerState::Partial {
                (
                    ServiceStatus::Partial,
                    "Only some requested containers are running.",
                )
            } else {
                (
                    ServiceStatus::Error,
                    "Docker completed, but no requested containers are running.",
                )
            };
            let message = message.to_string();
            let mut failed = runtime_state(&service, status, RuntimeMode::Docker);
            failed.error = Some(message.clone());
            set_runtime_state(app, state, project_id, failed);
            return Err(AppError::CommandFailed {
                command: service.command,
                message,
            });
        }
        let mut running = runtime_state(&service, ServiceStatus::Running, RuntimeMode::Docker);
        running.port_status = port_status(service.port).unwrap_or(None);
        set_runtime_state(app, state, project_id, running.clone());
        return Ok(running);
    }

    let mut child = match spawn_process(&service.command, &cwd) {
        Ok(child) => child,
        Err(error) => {
            let mut failed = runtime_state(&service, ServiceStatus::Error, RuntimeMode::Process);
            failed.error = Some(error.reason());
            set_runtime_state(app, state, project_id, failed);
            return Err(error);
        }
    };
    let pid = child.id();
    let tree = process_tree::ProcessTree::attach(&child);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(child));
    let session = uuid::Uuid::new_v4().to_string();
    {
        let mut guard = state
            .inner
            .lock()
            .map_err(|_| AppError::Storage("State lock poisoned.".into()))?;
        guard.processes.insert(
            service_key.clone(),
            ManagedProcess {
                child: child.clone(),
                tree,
            },
        );
        guard.logs.remove(&service_key);
        guard.detected_ports.remove(&service_key);
        guard
            .log_sessions
            .insert(service_key.clone(), session.clone());
    }
    let mut starting = runtime_state(&service, ServiceStatus::Starting, RuntimeMode::Process);
    starting.pid = Some(pid);
    set_runtime_state(app, state, project_id, starting);

    if let Some(reader) = stdout {
        spawn_log_reader(
            reader,
            state.clone(),
            service_key.clone(),
            session.clone(),
            LogStream::Stdout,
        );
    }
    if let Some(reader) = stderr {
        spawn_log_reader(
            reader,
            state.clone(),
            service_key,
            session,
            LogStream::Stderr,
        );
    }
    // A launcher can exit immediately (e.g. a missing npm script). Let its
    // monitor publish the exit before acknowledging startup in that case.
    let (startup, result) = std::sync::mpsc::sync_channel(1);
    spawn_process_monitor(
        app.clone(),
        state.clone(),
        project_id.to_string(),
        service.clone(),
        child,
        startup,
    );
    let _ = result.recv();
    let latest = get_service_runtime(state, project_id, &service);
    if latest.status == ServiceStatus::Error {
        return Err(AppError::CommandFailed {
            command: service.command,
            message: latest.error.unwrap_or_default(),
        });
    }
    Ok(latest)
}

pub fn stop_service(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let lock = state.project_lock(project_id)?;
    let _operation = lock_operations(&lock)?;
    stop_service_inner(app, state, project_id, service_id, false)
}

fn stop_service_inner(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    service_id: &str,
    explicit: bool,
) -> AppResult<ServiceRuntimeState> {
    let project = project_service::get_project(state, project_id)?;
    let service = project
        .services
        .iter()
        .find(|service| service.id == service_id)
        .cloned()
        .ok_or_else(|| AppError::ServiceNotFound(service_id.into()))?;
    let service_key = key(project_id, service_id);
    let current = get_service_runtime(state, project_id, &service);
    let managed = {
        let mut guard = state
            .inner
            .lock()
            .map_err(|_| AppError::Storage("State lock poisoned.".into()))?;
        let managed = guard.processes.get(&service_key).cloned();
        let mut stopping = current.clone();
        stopping.status = ServiceStatus::Stopping;
        stopping.error = None;
        if managed.is_some() {
            guard.runtime.insert(service_key.clone(), stopping.clone());
        }
        managed.map(|process| (process, stopping))
    };

    if let Some((process, stopping)) = managed {
        emit_runtime(app, project_id, &stopping);
        let result =
            terminate_process(&process).and_then(|_| wait_until_stopped(state, &service_key));
        if let Err(error) = result {
            let mut failed = current;
            failed.status = ServiceStatus::Error;
            failed.error = Some(error.reason());
            if let Ok(mut guard) = state.inner.lock() {
                if guard.processes.contains_key(&service_key) {
                    guard.runtime.insert(service_key, failed.clone());
                    drop(guard);
                    emit_runtime(app, project_id, &failed);
                }
            }
            return Err(error);
        }
        return Ok(get_service_runtime(state, project_id, &service));
    }

    if docker_service::is_managed(&service.command) {
        let cwd = resolve_working_directory(&project.path, service.cwd.as_deref())?;
        let down = explicit && docker_service::targets_entire_project(&service.command);
        let stopping = runtime_state(&service, ServiceStatus::Stopping, RuntimeMode::Docker);
        set_runtime_state(app, state, project_id, stopping);
        match docker_service::stop(&service.command, &cwd, down) {
            Ok(()) => {
                let mut stopped =
                    runtime_state(&service, ServiceStatus::Stopped, RuntimeMode::Docker);
                stopped.port_status = Some(PortStatus::Available);
                set_runtime_state(app, state, project_id, stopped.clone());
                return Ok(stopped);
            }
            Err(error) => {
                let mut failed = current;
                failed.status = ServiceStatus::Error;
                failed.error = Some(error.reason());
                set_runtime_state(app, state, project_id, failed);
                return Err(error);
            }
        }
    }

    Ok(get_service_runtime(state, project_id, &service))
}

pub fn restart_service(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let lock = state.project_lock(project_id)?;
    let _operation = lock_operations(&lock)?;
    stop_service_inner(app, state, project_id, service_id, false)?;
    start_service_inner(app, state, project_id, service_id)
}

pub fn build_service(
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<BuildResult> {
    let lock = state.project_lock(project_id)?;
    let _operation = lock_operations(&lock)?;
    let project = project_service::get_project(state, project_id)?;
    let service = project
        .services
        .iter()
        .find(|service| service.id == service_id)
        .cloned()
        .ok_or_else(|| AppError::ServiceNotFound(service_id.into()))?;
    let cwd = resolve_working_directory(&project.path, service.cwd.as_deref())?;
    let configured_command = service
        .build_command
        .as_deref()
        .filter(|command| !command.trim().is_empty());
    let is_docker = docker_service::is_compose_up(&service.command);
    let command = configured_command.unwrap_or("docker compose build");
    let output = if configured_command.is_none() && is_docker {
        docker_service::build(&service.command, &cwd)?
    } else {
        process_tree::capture(
            &mut service_command(command, &cwd)?,
            Duration::from_secs(30 * 60),
        )
        .map_err(|error| AppError::CommandFailed {
            command: command.into(),
            message: error.to_string(),
        })?
    };
    let output_text = command_output_text(&output);
    if !output.status.success() {
        return Err(AppError::CommandFailed {
            command: command.into(),
            message: if output_text.trim().is_empty() {
                "Build command failed.".into()
            } else {
                output_text.trim().to_string()
            },
        });
    }
    Ok(BuildResult {
        success: true,
        output: output_text,
    })
}

fn runtime_state(
    service: &Service,
    status: ServiceStatus,
    mode: RuntimeMode,
) -> ServiceRuntimeState {
    ServiceRuntimeState {
        service_id: service.id.clone(),
        detected_port: None,
        status: status.clone(),
        mode: Some(mode),
        pid: None,
        port: service.port,
        port_status: service.port.map(|_| {
            if matches!(status, ServiceStatus::Starting) {
                PortStatus::Checking
            } else {
                PortStatus::Unknown
            }
        }),
        error: None,
    }
}

fn get_service_runtime(
    state: &AppState,
    project_id: &str,
    service: &Service,
) -> ServiceRuntimeState {
    let runtime = state.inner.lock().ok().and_then(|guard| {
        let service_key = key(project_id, &service.id);
        let mut runtime = guard.runtime.get(&service_key)?.clone();
        runtime.detected_port = guard.detected_ports.get(&service_key).copied();
        Some(runtime)
    });
    runtime.unwrap_or_else(|| ServiceRuntimeState {
        service_id: service.id.clone(),
        detected_port: None,
        status: ServiceStatus::Stopped,
        mode: None,
        pid: None,
        port: service.port,
        port_status: service.port.map(|_| PortStatus::Unknown),
        error: None,
    })
}

fn set_runtime_state(
    app: &impl StatusSink,
    state: &AppState,
    project_id: &str,
    runtime: ServiceRuntimeState,
) {
    if let Ok(mut guard) = state.inner.lock() {
        guard
            .runtime
            .insert(key(project_id, &runtime.service_id), runtime.clone());
    }
    emit_runtime(app, project_id, &runtime);
}

fn emit_runtime(app: &impl StatusSink, project_id: &str, runtime: &ServiceRuntimeState) {
    let event = ServiceStatusEvent {
        event_type: "service:status",
        project_id: project_id.to_string(),
        service_id: runtime.service_id.clone(),
        status: runtime.status.clone(),
        pid: runtime.pid,
        error: runtime.error.clone(),
    };
    app.publish(event);
}

fn append_log(
    state: &AppState,
    service_key: &str,
    session: &str,
    stream: LogStream,
    message: String,
) {
    if message.is_empty() {
        return;
    }
    let port = detect_local_port(&message);
    let entry = ServiceLogEntry {
        timestamp: chrono_like_timestamp(),
        stream,
        message,
    };
    if let Ok(mut guard) = state.inner.lock() {
        if guard.log_sessions.get(service_key).map(String::as_str) != Some(session) {
            return;
        }
        if let Some(port) = port {
            guard
                .detected_ports
                .entry(service_key.into())
                .or_insert(port);
        }
        let entries = guard.logs.entry(service_key.into()).or_default();
        entries.push(entry);
        if entries.len() > 500 {
            let excess = entries.len() - 500;
            entries.drain(0..excess);
        }
    }
}

fn detect_local_port(message: &str) -> Option<u16> {
    let plain;
    let message = if message.contains("\x1b[") {
        plain = strip_terminal_codes(message);
        plain.as_str()
    } else {
        message
    };
    ["localhost:", "127.0.0.1:", "0.0.0.0:", "[::1]:"]
        .into_iter()
        .find_map(|host| {
            message.match_indices(host).find_map(|(start, _)| {
                if message[..start].ends_with(|character: char| {
                    character.is_ascii_alphanumeric() || matches!(character, '.' | '-')
                }) {
                    return None;
                }
                let rest = &message[start + host.len()..];
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                rest[..digits].parse::<u16>().ok().filter(|port| *port != 0)
            })
        })
}

fn command_output_text(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.trim().is_empty() {
        stdout.into_owned()
    } else if stdout.trim().is_empty() {
        stderr.into_owned()
    } else {
        format!("{stdout}{stderr}")
    }
}

fn spawn_log_reader<R: Read + Send + 'static>(
    reader: R,
    state: AppState,
    service_key: String,
    session: String,
    stream: LogStream,
) {
    thread::spawn(move || {
        read_output(reader, |message| {
            append_log(&state, &service_key, &session, stream.clone(), message);
        });
    });
}

fn strip_terminal_codes(message: &str) -> String {
    let mut chars = message.chars().peekable();
    let mut cleaned = String::with_capacity(message.len());
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            chars.find(|ch| ('@'..='~').contains(ch));
        } else {
            cleaned.push(ch);
        }
    }
    cleaned
}

// Flush each read, including progress output without a newline. Carry incomplete
// UTF-8 sequences forward instead of corrupting a character at the pipe boundary.
fn read_output(mut reader: impl Read, mut record: impl FnMut(String)) {
    let mut bytes = [0u8; 8192];
    let mut pending = 0;
    loop {
        let count = match reader.read(&mut bytes[pending..]) {
            Ok(0) => break,
            Ok(n) => n + pending,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let tail = &bytes[count.saturating_sub(4)..count];
        pending = tail
            .iter()
            .rposition(|byte| byte & 0xc0 != 0x80)
            .map(|index| &tail[index..])
            .filter(|suffix| {
                std::str::from_utf8(suffix).is_err_and(|error| error.error_len().is_none())
            })
            .map_or(0, |suffix| suffix.len());
        let complete = count - pending;
        for line in String::from_utf8_lossy(&bytes[..complete]).split_inclusive('\n') {
            record(line.to_owned());
        }
        bytes.copy_within(complete..count, 0);
    }
    if pending > 0 {
        record(String::from_utf8_lossy(&bytes[..pending]).into_owned());
    }
}

fn spawn_process_monitor(
    app: impl StatusSink,
    state: AppState,
    project_id: String,
    service: Service,
    child: Arc<Mutex<Child>>,
    startup: std::sync::mpsc::SyncSender<()>,
) {
    thread::spawn(move || {
        let mut starting = true;
        let began = std::time::Instant::now();
        let result = loop {
            let process_state = child
                .lock()
                .ok()
                .and_then(|mut process| process.try_wait().ok());
            match process_state {
                Some(Some(status)) => break Some(status),
                Some(None) => {
                    if starting && began.elapsed() >= Duration::from_millis(150) {
                        let mut running = get_service_runtime(&state, &project_id, &service);
                        if running.status == ServiceStatus::Starting {
                            running.status = ServiceStatus::Running;
                            running.port_status = port_status(service.port).unwrap_or(None);
                            set_runtime_state(&app, &state, &project_id, running);
                        }
                        starting = false;
                        let _ = startup.try_send(());
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                None => break None,
            }
        };
        let service_key = key(&project_id, &service.id);
        if let Ok(mut guard) = state.inner.lock() {
            let was_stopping = guard
                .runtime
                .get(&service_key)
                .is_some_and(|runtime| runtime.status == ServiceStatus::Stopping);
            let mut runtime = runtime_state(&service, ServiceStatus::Stopped, RuntimeMode::Process);
            if !was_stopping && !result.is_some_and(|status| status.success()) {
                runtime.status = ServiceStatus::Error;
                runtime.error = Some(match result {
                    Some(status) => format!("Process exited ({status})."),
                    None => "Could not read the process exit status.".into(),
                });
            }
            guard.processes.remove(&service_key);
            guard.runtime.insert(service_key, runtime.clone());
            drop(guard);
            emit_runtime(&app, &project_id, &runtime);
        }
    });
}

fn wait_until_stopped(state: &AppState, service_key: &str) -> AppResult<()> {
    for _ in 0..120 {
        let running = state
            .inner
            .lock()
            .map_err(|_| AppError::Storage("State lock poisoned.".into()))?
            .processes
            .contains_key(service_key);
        if !running {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err(AppError::ProcessStillStopping)
}

fn terminate_process(process: &ManagedProcess) -> AppResult<()> {
    let mut child = process
        .child
        .lock()
        .map_err(|_| AppError::Storage("Process lock poisoned.".into()))?;
    process
        .tree
        .terminate(&mut child)
        .map_err(|error| AppError::CommandFailed {
            command: format!("stop process {}", child.id()),
            message: error.to_string(),
        })
}

fn resolve_working_directory(project_path: &str, cwd: Option<&str>) -> AppResult<PathBuf> {
    let path = cwd
        .map(|value| Path::new(value).to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let resolved = if path.is_absolute() {
        path
    } else {
        PathBuf::from(project_path).join(path)
    };
    if !resolved.is_dir() {
        return Err(AppError::InvalidProjectPath(format!(
            "Working directory does not exist: {}",
            resolved.display()
        )));
    }
    Ok(resolved)
}

fn port_status(port: Option<u16>) -> AppResult<Option<PortStatus>> {
    port.map(|value| {
        port_service::is_listening(value).map(|listening| {
            if listening {
                PortStatus::Listening
            } else {
                PortStatus::Available
            }
        })
    })
    .transpose()
}

fn spawn_process(command: &str, cwd: &Path) -> AppResult<Child> {
    let mut process = service_command(command, cwd)?;
    process.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::MissingExecutable(process.get_program().to_string_lossy().into_owned())
        } else {
            AppError::CommandFailed {
                command: command.into(),
                message: error.to_string(),
            }
        }
    })
}

fn service_command(command: &str, cwd: &Path) -> AppResult<Command> {
    let tokens = tokenize_command(command)?;
    let (program, args) = tokens
        .split_first()
        .ok_or_else(|| AppError::InvalidCommand(command.into()))?;
    let program = windows_program(program);
    let mut process = Command::new(&program);
    process
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    process_tree::configure_service(&mut process);
    Ok(process)
}

fn spawn_shell_command(command: &str, cwd: &Path) -> AppResult<std::process::Output> {
    #[cfg(windows)]
    let mut process = {
        use std::os::windows::process::CommandExt;
        let mut shell = Command::new("cmd.exe");
        shell
            .args(["/D", "/S", "/C"])
            .raw_arg(format!("\"{command}\""));
        shell
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut shell = Command::new("sh");
        shell.args(["-lc", command]);
        shell
    };
    process
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    process_tree::capture(&mut process, Duration::from_secs(15 * 60)).map_err(|error| {
        AppError::CommandFailed {
            command: command.into(),
            message: error.to_string(),
        }
    })
}

pub(crate) fn tokenize_command(command: &str) -> AppResult<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut started = false;
    for character in command.chars() {
        match (quote, character) {
            (Some(active), value) if value == active => quote = None,
            (Some(_), value) => current.push(value),
            (None, '\'' | '"') => {
                started = true;
                quote = Some(character);
            }
            (None, value) if value.is_whitespace() => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, value) => {
                started = true;
                current.push(value);
            }
        }
    }
    if quote.is_some() {
        return Err(AppError::InvalidCommand(
            "Unclosed quote in command.".into(),
        ));
    }
    if started {
        tokens.push(current);
    }
    #[cfg(windows)]
    {
        // Accept the PowerShell call operator without executing a shell script.
        if tokens.first().is_some_and(|token| token == "&") {
            tokens.remove(0);
            if tokens.is_empty() {
                return Err(AppError::InvalidCommand("Missing program after &".into()));
            }
        }
        if let Some(program) = tokens.first_mut() {
            *program = expand_program_path(program)?;
        }
    }
    Ok(tokens)
}

#[cfg(windows)]
fn expand_program_path(program: &str) -> AppResult<String> {
    // Only resolve the executable prefix; arguments remain literal, including $ and %.
    let (name, suffix) = if program
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("$env:"))
    {
        let rest = &program[5..];
        rest.split_at(rest.find(['/', '\\']).unwrap_or(rest.len()))
    } else if let Some(pair) = program.strip_prefix('%').and_then(|s| s.split_once('%')) {
        pair
    } else {
        return Ok(program.into());
    };
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return Err(AppError::InvalidCommand(
            "Invalid program path variable".into(),
        ));
    }
    let value = std::env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::InvalidCommand(format!("Missing environment variable: {name}")))?;
    Ok(format!("{value}{suffix}"))
}

fn windows_program(program: &str) -> String {
    if !cfg!(windows) {
        return program.into();
    }
    if !matches!(
        program.to_ascii_lowercase().as_str(),
        "npm" | "pnpm" | "yarn" | "npx" | "yarnpkg" | "corepack" | "pnpx"
    ) {
        return program.into();
    }
    // Respect PATH order for version managers that provide .exe shims instead of .cmd.
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        if !directory.is_absolute() {
            continue;
        }
        for extension in ["exe", "cmd", "bat"] {
            let path = directory.join(format!("{program}.{extension}"));
            if path.is_file() {
                return path.to_string_lossy().into_owned();
            }
        }
    }
    program.into()
}

fn chrono_like_timestamp() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn service_accepts_windows_call_operator_and_path_variables() {
        let cwd = std::env::current_dir().unwrap();
        for command in [
            r#"& "$env:SystemRoot\System32\whoami.exe" /user"#,
            r#""%SystemRoot%\System32\whoami.exe" /user"#,
        ] {
            let process = service_command(command, &cwd).unwrap();
            assert!(Path::new(process.get_program()).is_file());
            assert_eq!(process.get_args().collect::<Vec<_>>(), ["/user"]);
        }
        let mut child = spawn_process(
            r#"& "$env:SystemRoot\System32\cmd.exe" /d /c echo ready"#,
            &cwd,
        )
        .unwrap();
        assert!(child.wait().unwrap().success());
        let mut line = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        assert!(service_command("&", &cwd).is_err());
        assert!(
            service_command(r#""$env:LAUNCHYARD_MISSING_PATH_TEST\program.exe""#, &cwd).is_err()
        );
    }

    #[test]
    fn service_lifecycle_tracks_real_child_and_releases_port() {
        #[derive(Clone)]
        struct Events(std::sync::mpsc::Sender<ServiceStatusEvent>);
        impl StatusSink for Events {
            fn publish(&self, event: ServiceStatusEvent) {
                let _ = self.0.send(event);
            }
        }
        let (sender, events) = std::sync::mpsc::channel();
        let app = Events(sender);
        let directory =
            std::env::temp_dir().join(format!("launchyard test {}", uuid::Uuid::new_v4()));
        let state = AppState::load(directory.join("projects.json")).unwrap();
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let script = format!("const net=require('net'); net.createServer().listen({port},'127.0.0.1',()=>{{console.error('warning');process.stdout.write('ready')}})");
        std::fs::write(directory.join("listener.cjs"), script).unwrap();
        std::fs::write(
            directory.join("package.json"),
            r#"{"name":"fixture","scripts":{"dev":"node listener.cjs"}}"#,
        )
        .unwrap();
        let project = project_service::add_project(
            &state,
            crate::models::ProjectInput {
                name: "Test".into(),
                path: directory.to_string_lossy().into_owned(),
                services: Some(vec![crate::models::ServiceInput {
                    id: None,
                    name: "test".into(),
                    command: "npm --silent run dev".into(),
                    cwd: None,
                    build_command: None,
                    port: Some(port),
                }]),
            },
        )
        .unwrap();
        let id = &project.id;
        let service = &project.services[0].id;
        let start = || start_service(&app, &state, id, service).unwrap();
        let ready =
            || {
                for _ in 0..400 {
                    let logs = get_logs(&state, id, service).unwrap();
                    if logs.iter().any(|line| {
                        line.message == "ready" && matches!(line.stream, LogStream::Stdout)
                    }) && logs.iter().any(|line| {
                        line.message.trim() == "warning" && matches!(line.stream, LogStream::Stderr)
                    }) {
                        assert_eq!(logs.len(), 2);
                        assert!(port_service::is_listening(port).unwrap());
                        return;
                    }
                    thread::sleep(Duration::from_millis(30));
                }
                stop_managed_processes(&state);
                panic!("listener did not publish both streams");
            };
        let first = start().pid.unwrap();
        ready();
        assert_eq!(start().pid, Some(first));
        let next = restart_service(&app, &state, id, service).unwrap();
        assert_ne!(next.pid.unwrap(), first);
        ready();
        let stopped = stop_service(&app, &state, id, service).unwrap();
        assert_eq!(stopped.status, ServiceStatus::Stopped);
        assert!(stopped.pid.is_none());
        let statuses: Vec<_> = events.try_iter().map(|event| event.status).collect();
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == ServiceStatus::Running)
                .count(),
            2
        );
        assert_eq!(statuses.last(), Some(&ServiceStatus::Stopped));
        port_service::ensure_available(port).unwrap();
        std::fs::remove_file(directory.join("listener.cjs")).unwrap();
        std::fs::remove_file(directory.join("package.json")).unwrap();
        std::fs::remove_file(directory.join("projects.json")).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn detects_vite_url_with_terminal_colours() {
        assert_eq!(
            detect_local_port("Local: http://localhost:\x1b[1m5173\x1b[22m/"),
            Some(5173)
        );
    }

    #[test]
    fn preserves_split_utf8_character_in_long_log() {
        let message = format!("{}ไทย\n", "x".repeat(8191));
        let mut result = String::new();
        read_output(message.as_bytes(), |chunk| result.push_str(&chunk));
        assert!(result.ends_with("ไทย\n"));
    }

    #[test]
    fn preserves_empty_quoted_service_arguments() {
        assert_eq!(
            tokenize_command(r#"node script.js "" end"#).unwrap(),
            ["node", "script.js", "", "end"]
        );
    }

    #[test]
    fn tokenizes_quoted_arguments() {
        let tokens = tokenize_command(r#"npm run "dev:local" -- --host "127.0.0.1""#)
            .expect("tokenize command");
        assert_eq!(
            tokens,
            ["npm", "run", "dev:local", "--", "--host", "127.0.0.1"]
        );
    }

    #[test]
    fn captures_real_output_after_non_utf8_and_preserves_line_endings() {
        let mut messages = Vec::new();
        read_output(&b"first\r\n\xff\nlast"[..], |message| {
            messages.push(message)
        });
        assert_eq!(messages, ["first\r\n", "\u{fffd}\n", "last"]);
    }

    #[test]
    fn detects_only_valid_local_ports() {
        assert_eq!(
            detect_local_port("Local: http://localhost:5173/"),
            Some(5173)
        );
        assert_eq!(detect_local_port("http://[::1]:3000"), Some(3000));
        assert_eq!(detect_local_port("https://notlocalhost:3000"), None);
        assert_eq!(detect_local_port("localhost:65536"), None);
    }

    #[cfg(windows)]
    #[test]
    fn runs_windows_shell_pipelines_and_preserves_quoted_arguments() {
        let cwd = std::env::current_dir().expect("current directory");
        let output = spawn_shell_command(r#"echo devdeck test|findstr /C:"devdeck test""#, &cwd)
            .expect("run Windows pipeline");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("devdeck test"));
    }

    #[test]
    fn terminate_process_stops_the_managed_child() {
        let mut process = if cfg!(windows) {
            let mut command = Command::new("cmd.exe");
            command.args(["/C", "ping 127.0.0.1 -n 30 >NUL"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "sleep 30"]);
            command
        };
        process
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        process_tree::configure_service(&mut process);
        let child = process.spawn().expect("spawn test process");
        let tree = process_tree::ProcessTree::attach(&child);
        let child = Arc::new(Mutex::new(child));

        terminate_process(&ManagedProcess {
            child: child.clone(),
            tree,
        })
        .expect("terminate test process");
        for _ in 0..40 {
            if child
                .lock()
                .expect("lock test child")
                .try_wait()
                .expect("poll test child")
                .is_some()
            {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("test process did not stop");
    }

    #[test]
    fn runs_project_shell_command_and_captures_output() {
        let cwd = std::env::current_dir().expect("read current directory");
        let command = if cfg!(windows) {
            "echo devdeck"
        } else {
            "printf devdeck"
        };
        let output = spawn_shell_command(command, &cwd).expect("run shell command");

        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("devdeck"));
    }
}
