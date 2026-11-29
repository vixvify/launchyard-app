use crate::error::{AppError, AppResult};
use crate::models::{
    BuildResult, LogStream, PortStatus, ProjectCommandResult, ProjectRuntimeState, RuntimeMode,
    Service, ServiceLogEntry, ServiceRuntimeState, ServiceStatus, ServiceStatusEvent,
};
use crate::services::{docker_service, port_service, process_tree, project_service};
use crate::state::{key, AppState, ManagedProcess};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

pub fn lock_operations(state: &AppState) -> AppResult<std::sync::MutexGuard<'_, ()>> {
    state
        .operations
        .lock()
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
        if docker_service::is_compose_up(&service.command) && !is_transition {
            match resolve_working_directory(&project.path, service.cwd.as_deref())
                .and_then(|cwd| docker_service::is_running(&service.command, &cwd))
            {
                Ok(true) => {
                    runtime = runtime_state(service, ServiceStatus::Running, RuntimeMode::Docker);
                    runtime.port_status = port_status(service.port).unwrap_or(None);
                }
                Ok(false) => {
                    if runtime.status != ServiceStatus::Error {
                        runtime =
                            runtime_state(service, ServiceStatus::Stopped, RuntimeMode::Docker);
                    }
                }
                Err(error) => {
                    runtime = runtime_state(service, ServiceStatus::Error, RuntimeMode::Docker);
                    runtime.error = Some(error.to_string());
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
    if docker_service::is_compose_up(&service.command) {
        let cwd = resolve_working_directory(&project.path, service.cwd.as_deref())?;
        let output = docker_service::logs(&service.command, &cwd)?;
        return Ok([
            (LogStream::Stdout, output.stdout),
            (LogStream::Stderr, output.stderr),
        ]
        .into_iter()
        .filter(|(_, bytes)| !bytes.is_empty())
        .map(|(stream, bytes)| {
            const MAX_BYTES: usize = 128 * 1024;
            ServiceLogEntry {
                timestamp: chrono_like_timestamp(),
                stream,
                message: String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(MAX_BYTES)..])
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
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
) -> AppResult<ProjectRuntimeState> {
    let _operation = lock_operations(state)?;
    let project = project_service::get_project(state, project_id)?;
    let mut failures = Vec::new();
    for service in &project.services {
        if let Err(error) = start_service_inner(app, state, project_id, &service.id) {
            failures.push(format!("{}: {error}", service.name));
        }
    }
    finish_batch("Start all", failures)?;
    get_project_runtime(state, project_id)
}

pub fn stop_project(
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
) -> AppResult<ProjectRuntimeState> {
    let _operation = lock_operations(state)?;
    stop_project_services(app, state, project_id, true)?;
    get_project_runtime(state, project_id)
}

pub fn stop_project_services(
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
    explicit: bool,
) -> AppResult<()> {
    let project = project_service::get_project(state, project_id)?;
    let mut failures = Vec::new();
    for service in project.services.iter().rev() {
        if !explicit
            && docker_service::is_compose_up(&service.command)
            && !matches!(
                get_service_runtime(state, project_id, service).mode,
                Some(RuntimeMode::Docker)
            )
        {
            continue;
        }
        if let Err(error) = stop_service_inner(app, state, project_id, &service.id, explicit) {
            failures.push(format!("{}: {error}", service.name));
        }
    }
    finish_batch("Stop all", failures)
}

pub fn clear_project_runtime(state: &AppState, project_id: &str) {
    if let Ok(mut data) = state.inner.lock() {
        let prefix = format!("{project_id}:");
        data.runtime.retain(|key, _| !key.starts_with(&prefix));
        data.logs.retain(|key, _| !key.starts_with(&prefix));
        data.log_sessions.retain(|key, _| !key.starts_with(&prefix));
        data.detected_ports
            .retain(|key, _| !key.starts_with(&prefix));
    }
}

fn finish_batch(command: &str, failures: Vec<String>) -> AppResult<()> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::CommandFailed {
            command: command.into(),
            message: failures.join("\n"),
        })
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
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let _operation = lock_operations(state)?;
    start_service_inner(app, state, project_id, service_id)
}

fn start_service_inner(
    app: &AppHandle,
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

    let cwd = resolve_working_directory(&project.path, service.cwd.as_deref())?;
    let is_docker = docker_service::is_compose_up(&service.command);
    if is_docker {
        match docker_service::requested_services_running(&service.command, &cwd) {
            Ok(true) => {
                let mut running =
                    runtime_state(&service, ServiceStatus::Running, RuntimeMode::Docker);
                running.port_status = port_status(service.port)?;
                set_runtime_state(app, state, project_id, running.clone());
                return Ok(running);
            }
            Ok(false) => {}
            Err(error) => {
                let failed = error.to_string();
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
            failed.error = Some(error.to_string());
            set_runtime_state(app, state, project_id, failed);
            return Err(error);
        }
    }

    if is_docker {
        let starting = runtime_state(&service, ServiceStatus::Starting, RuntimeMode::Docker);
        set_runtime_state(app, state, project_id, starting);
        let started = match docker_service::start(&service.command, &cwd)
            .and_then(|_| docker_service::requested_services_running(&service.command, &cwd))
        {
            Ok(started) => started,
            Err(error) => {
                let mut failed = runtime_state(&service, ServiceStatus::Error, RuntimeMode::Docker);
                failed.error = Some(error.to_string());
                set_runtime_state(app, state, project_id, failed);
                return Err(error);
            }
        };
        if !started {
            let message =
                "Docker Compose completed, but not all requested services are running.".to_string();
            let mut failed = runtime_state(&service, ServiceStatus::Error, RuntimeMode::Docker);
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
            failed.error = Some(error.to_string());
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
    let mut running = runtime_state(&service, ServiceStatus::Running, RuntimeMode::Process);
    running.pid = Some(pid);
    running.port_status = port_status(service.port).unwrap_or(None);
    set_runtime_state(app, state, project_id, running.clone());
    spawn_process_monitor(
        app.clone(),
        state.clone(),
        project_id.to_string(),
        service.clone(),
        child,
    );
    Ok(running)
}

pub fn stop_service(
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let _operation = lock_operations(state)?;
    stop_service_inner(app, state, project_id, service_id, false)
}

fn stop_service_inner(
    app: &AppHandle,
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
            failed.error = Some(error.to_string());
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

    if docker_service::is_compose_up(&service.command) {
        let cwd = resolve_working_directory(&project.path, service.cwd.as_deref())?;
        let down = explicit && docker_service::targets_entire_project(&service.command);
        if !down && !docker_service::is_running(&service.command, &cwd)? {
            return Ok(current);
        }
        let mut stopping = current.clone();
        stopping.status = ServiceStatus::Stopping;
        stopping.error = None;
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
                failed.error = Some(error.to_string());
                set_runtime_state(app, state, project_id, failed);
                return Err(error);
            }
        }
    }

    Ok(get_service_runtime(state, project_id, &service))
}

pub fn restart_service(
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<ServiceRuntimeState> {
    let _operation = lock_operations(state)?;
    stop_service_inner(app, state, project_id, service_id, false)?;
    start_service_inner(app, state, project_id, service_id)
}

pub fn build_service(
    state: &AppState,
    project_id: &str,
    service_id: &str,
) -> AppResult<BuildResult> {
    let _operation = lock_operations(state)?;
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
    app: &AppHandle,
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

fn emit_runtime(app: &AppHandle, project_id: &str, runtime: &ServiceRuntimeState) {
    let event = ServiceStatusEvent {
        event_type: "service:status",
        project_id: project_id.to_string(),
        service_id: runtime.service_id.clone(),
        status: runtime.status.clone(),
        pid: runtime.pid,
        error: runtime.error.clone(),
    };
    let _ = app.emit("service:status", event);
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
            guard.detected_ports.insert(service_key.into(), port);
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

fn read_output(reader: impl Read, mut record: impl FnMut(String)) {
    const MAX_ENTRY_BYTES: u64 = 8 * 1024;
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        match reader
            .by_ref()
            .take(MAX_ENTRY_BYTES)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => break,
            Ok(_) => record(String::from_utf8_lossy(&bytes).into_owned()),
            Err(_) => break,
        }
    }
}

fn spawn_process_monitor(
    app: AppHandle,
    state: AppState,
    project_id: String,
    service: Service,
    child: Arc<Mutex<Child>>,
) {
    thread::spawn(move || {
        let result = loop {
            let process_state = child
                .lock()
                .ok()
                .and_then(|mut process| process.try_wait().ok());
            match process_state {
                Some(Some(status)) => break Some(status),
                Some(None) => thread::sleep(Duration::from_millis(50)),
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
    service_command(command, cwd)?
        .spawn()
        .map_err(|error| AppError::CommandFailed {
            command: command.into(),
            message: if error.kind() == std::io::ErrorKind::NotFound {
                format!("Executable not found on PATH: {command}")
            } else {
                error.to_string()
            },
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
    for character in command.chars() {
        match (quote, character) {
            (Some(active), value) if value == active => quote = None,
            (Some(_), value) => current.push(value),
            (None, '\'' | '"') => quote = Some(character),
            (None, value) if value.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            (None, value) => current.push(value),
        }
    }
    if quote.is_some() {
        return Err(AppError::InvalidCommand(
            "Unclosed quote in command.".into(),
        ));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

fn windows_program(program: &str) -> String {
    if !cfg!(windows) {
        return program.into();
    }
    match program.to_ascii_lowercase().as_str() {
        "npm" | "pnpm" | "yarn" => format!("{program}.cmd"),
        _ => program.into(),
    }
}

fn chrono_like_timestamp() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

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
