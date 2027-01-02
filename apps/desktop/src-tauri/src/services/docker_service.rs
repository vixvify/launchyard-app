use crate::error::{AppError, AppResult};
use crate::services::process_service::tokenize_command;
use crate::services::process_tree;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

// Only detached starts of explicit container names/IDs are managed here.
// Attached/interactive commands retain their own child-process lifecycle.
fn containers(tokens: &[String]) -> Option<&[String]> {
    let (program, mut args) = tokens.split_first()?;
    if !program.eq_ignore_ascii_case("docker") && !program.eq_ignore_ascii_case("docker.exe") {
        return None;
    }
    if args.first()?.eq_ignore_ascii_case("container") {
        args = &args[1..];
    }
    if !args.first()?.eq_ignore_ascii_case("start") {
        return None;
    }
    let mut names = &args[1..];
    if names.first().is_some_and(|s| s == "--") {
        names = &names[1..];
    }
    (!names.is_empty()
        && names.iter().all(|s| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        }))
    .then_some(names)
}

pub fn is_managed(command: &str) -> bool {
    tokenize_command(command)
        .is_ok_and(|tokens| containers(&tokens).is_some() || compose_indices(&tokens).is_some())
}

pub fn is_compose_up(command: &str) -> bool {
    let Ok(tokens) = tokenize_command(command) else {
        return false;
    };
    compose_indices(&tokens).is_some()
}

pub fn targets_entire_project(command: &str) -> bool {
    tokenize_command(command).ok().is_some_and(|tokens| {
        compose_indices(&tokens).is_some_and(|(_, up)| service_names(&tokens[up + 1..]).is_empty())
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum DockerState {
    Stopped,
    Partial,
    Running,
}

pub fn status(command: &str, cwd: &Path) -> AppResult<DockerState> {
    let tokens = tokenize_command(command)?;
    if let Some(names) = containers(&tokens) {
        let active = active_containers(command, cwd, names)?;
        return Ok(group_state(active.len(), names.len()));
    }
    let (_, up) =
        compose_indices(&tokens).ok_or_else(|| AppError::InvalidCommand(command.into()))?;
    let requested = service_names(&tokens[up + 1..]);
    let running = running_services(command, cwd)?;
    let active = if requested.is_empty() {
        running.len()
    } else {
        requested
            .iter()
            .filter(|name| running.contains(name))
            .count()
    };
    Ok(group_state(active, requested.len()))
}

fn group_state(active: usize, requested: usize) -> DockerState {
    match active {
        0 => DockerState::Stopped,
        n if n < requested => DockerState::Partial,
        _ => DockerState::Running,
    }
}

fn active_containers(command: &str, cwd: &Path, names: &[String]) -> AppResult<Vec<String>> {
    let mut args = vec![
        "inspect",
        "--type",
        "container",
        "--format",
        "{{if .State.Running}}{{.Id}}{{end}}",
    ];
    args.extend(names.iter().map(String::as_str));
    let output = run_docker(command, cwd, &args, 8)?;
    let ids: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    // Docker may return both live IDs and a missing-name error. Keep Stop
    // available for the surviving members, targeting only their inspected IDs.
    if !output.status.success() && ids.is_empty() {
        return Err(command_error(command, &output));
    }
    Ok(ids)
}

fn run_docker(command: &str, cwd: &Path, args: &[&str], timeout: u64) -> AppResult<Output> {
    let mut process = Command::new(if cfg!(windows) {
        "docker.exe"
    } else {
        "docker"
    });
    process.args(args).current_dir(cwd);
    capture(command, &mut process, timeout)
}

fn running_services(command: &str, cwd: &Path) -> AppResult<Vec<String>> {
    let output = run_compose(command, cwd, ComposeAction::Status)?;
    if !output.status.success() {
        return Err(command_error(command, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

pub fn logs(command: &str, cwd: &Path) -> AppResult<Vec<Output>> {
    let tokens = tokenize_command(command)?;
    if let Some(names) = containers(&tokens) {
        let mut outputs = Vec::new();
        for name in names {
            let output = run_docker(command, cwd, &["logs", "--tail", "200", name], 8)?;
            if !output.status.success() && output.stdout.is_empty() {
                return Err(command_error(command, &output));
            }
            outputs.push(output);
        }
        return Ok(outputs);
    }
    let output = run_compose(command, cwd, ComposeAction::Logs)?;
    if output.status.success() {
        Ok(vec![output])
    } else {
        Err(command_error(command, &output))
    }
}

pub fn start(command: &str, cwd: &Path) -> AppResult<()> {
    let tokens = tokenize_command(command)?;
    let output = if let Some(names) = containers(&tokens) {
        let mut args = vec!["start"];
        args.extend(names.iter().map(String::as_str));
        run_docker(command, cwd, &args, 120)?
    } else {
        run_compose(command, cwd, ComposeAction::Start)?
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(command, &output))
    }
}

pub fn build(command: &str, cwd: &Path) -> AppResult<Output> {
    run_compose(command, cwd, ComposeAction::Build)
}

pub fn stop(command: &str, cwd: &Path, down: bool) -> AppResult<()> {
    if let Some(names) = containers(&tokenize_command(command)?) {
        let ids = active_containers(command, cwd, names)?;
        if ids.is_empty() {
            return Ok(());
        }
        let mut args = vec!["stop"];
        args.extend(ids.iter().map(String::as_str));
        let output = run_docker(command, cwd, &args, 120)?;
        if !output.status.success() {
            return Err(command_error(command, &output));
        }
        if !active_containers(command, cwd, &ids)?.is_empty() {
            return Err(AppError::CommandFailed {
                command: command.into(),
                message: "A requested container is still running.".into(),
            });
        }
        return Ok(());
    }
    let action = if down {
        ComposeAction::Down
    } else {
        ComposeAction::Stop
    };
    let output = run_compose(command, cwd, action)?;
    if !output.status.success() {
        return Err(command_error(command, &output));
    }

    for _ in 0..10 {
        if status(command, cwd)? == DockerState::Stopped {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    let kill_output = run_compose(command, cwd, ComposeAction::Kill)?;
    if !kill_output.status.success() {
        return Err(command_error(command, &kill_output));
    }

    for _ in 0..10 {
        if status(command, cwd)? == DockerState::Stopped {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    Err(AppError::CommandFailed {
        command: command.into(),
        message: "Docker Compose reported success, but the requested container is still running."
            .into(),
    })
}

fn run_compose(command: &str, cwd: &Path, action: ComposeAction) -> AppResult<Output> {
    let tokens = tokenize_command(command)?;
    let (command_start, up_index) =
        compose_indices(&tokens).ok_or_else(|| AppError::InvalidCommand(command.into()))?;
    let mut args = tokens[command_start..up_index].to_vec();
    match action {
        ComposeAction::Start => {
            args.push("up".into());
            if !tokens[up_index + 1..]
                .iter()
                .any(|token| token == "-d" || token == "--detach")
            {
                args.push("-d".into());
            }
            args.extend(tokens[up_index + 1..].iter().cloned());
        }
        ComposeAction::Status => {
            args.extend([
                "ps".into(),
                "--services".into(),
                "--filter".into(),
                "status=running".into(),
            ]);
            args.extend(service_names(&tokens[up_index + 1..]));
        }
        ComposeAction::Down => {
            args.push("down".into());
        }
        ComposeAction::Logs => {
            args.extend([
                "logs".into(),
                "--no-color".into(),
                "--tail".into(),
                "200".into(),
            ]);
            args.extend(service_names(&tokens[up_index + 1..]));
        }
        ComposeAction::Kill => {
            args.push("kill".into());
            args.extend(service_names(&tokens[up_index + 1..]));
        }
        ComposeAction::Build => {
            args.push("build".into());
            args.extend(service_names(&tokens[up_index + 1..]));
        }
        ComposeAction::Stop => {
            args.push("stop".into());
            args.extend(service_names(&tokens[up_index + 1..]));
        }
    }
    let mut process = Command::new(command_program(&tokens));
    process
        .args(compose_args(&args, command_start == 2))
        .current_dir(cwd);
    let timeout = match action {
        ComposeAction::Status | ComposeAction::Logs => 8,
        ComposeAction::Build => 30 * 60,
        _ => 120,
    };
    capture(command, &mut process, timeout)
}

fn capture(command: &str, process: &mut Command, timeout: u64) -> AppResult<Output> {
    process_tree::capture(process, Duration::from_secs(timeout)).map_err(|error| {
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

fn service_names(tokens: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    let mut skip_next = false;
    for token in tokens {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(
            token.as_str(),
            "--scale"
                | "--pull"
                | "--timeout"
                | "-t"
                | "--wait-timeout"
                | "--attach"
                | "--no-attach"
                | "--exit-code-from"
        ) {
            skip_next = true;
            continue;
        }
        if token.starts_with('-') {
            continue;
        }
        names.push(token.clone());
    }
    names
}

fn compose_indices(tokens: &[String]) -> Option<(usize, usize)> {
    let start = compose_command_start(tokens)?;
    let mut index = start;
    while let Some(token) = tokens.get(index) {
        match token.as_str() {
            "up" => return Some((start, index)),
            "-f"
            | "--file"
            | "-p"
            | "--project-name"
            | "--project-directory"
            | "--env-file"
            | "--profile"
            | "--parallel"
            | "--progress"
            | "--ansi" => index += 2,
            flag if flag.starts_with('-') => index += 1,
            _ => return None,
        }
    }
    None
}

fn compose_command_start(tokens: &[String]) -> Option<usize> {
    if tokens.len() >= 2
        && (tokens[0].eq_ignore_ascii_case("docker")
            || tokens[0].eq_ignore_ascii_case("docker.exe"))
        && tokens[1].eq_ignore_ascii_case("compose")
    {
        Some(2)
    } else if tokens
        .first()
        .map(|token| {
            token.eq_ignore_ascii_case("docker-compose")
                || token.eq_ignore_ascii_case("docker-compose.exe")
        })
        .unwrap_or(false)
    {
        Some(1)
    } else {
        None
    }
}

fn compose_args(args: &[String], docker_compose_subcommand: bool) -> Vec<String> {
    let mut result = if docker_compose_subcommand {
        vec!["compose".to_string()]
    } else {
        Vec::new()
    };
    result.extend(args.iter().cloned());
    result
}

fn command_program(tokens: &[String]) -> &'static str {
    if tokens
        .first()
        .map(|token| {
            token.eq_ignore_ascii_case("docker-compose")
                || token.eq_ignore_ascii_case("docker-compose.exe")
        })
        .unwrap_or(false)
    {
        if cfg!(windows) {
            "docker-compose.exe"
        } else {
            "docker-compose"
        }
    } else if cfg!(windows) {
        "docker.exe"
    } else {
        "docker"
    }
}

fn command_error(command: &str, output: &Output) -> AppError {
    let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let normalized = message.to_ascii_lowercase();
    if normalized.contains("not recognized")
        || normalized.contains("cannot connect to the docker daemon")
        || normalized.contains("failed to connect to the docker api")
        || normalized.contains("npipe:")
    {
        AppError::DockerNotAvailable(message)
    } else {
        AppError::CommandFailed {
            command: command.into(),
            message,
        }
    }
}

#[derive(Clone, Copy)]
enum ComposeAction {
    Start,
    Status,
    Down,
    Kill,
    Build,
    Stop,
    Logs,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_groups_distinguish_some_from_all_running() {
        assert_eq!(group_state(0, 2), DockerState::Stopped);
        assert_eq!(group_state(1, 2), DockerState::Partial);
        assert_eq!(group_state(2, 2), DockerState::Running);
        assert_eq!(group_state(1, 0), DockerState::Running);
        assert_eq!(group_state(0, 0), DockerState::Stopped);
    }

    #[test]
    fn named_containers_are_managed_but_never_target_a_whole_project() {
        for command in [
            "docker start db cache",
            "docker.exe container start web-1",
            "docker start -- api_2",
        ] {
            assert!(is_managed(command));
            assert!(!targets_entire_project(command));
        }
        for command in [
            "docker start",
            "docker start -ai db",
            "docker run web",
            "docker start db && echo foo",
        ] {
            assert!(!is_managed(command));
        }
    }

    #[test]
    fn recognizes_compose_up_with_or_without_detached_mode() {
        assert!(is_compose_up("docker compose up database"));
        assert!(is_compose_up("docker compose up -d database"));
    }

    #[test]
    fn uses_down_for_a_whole_compose_project() {
        let tokens = tokenize_command("docker compose up -d").expect("parse compose command");
        assert_eq!(compose_command_start(&tokens), Some(2));
    }

    #[test]
    fn recognizes_legacy_docker_compose() {
        let tokens = tokenize_command("docker-compose up -d").expect("parse compose command");
        assert_eq!(compose_command_start(&tokens), Some(1));
    }

    #[test]
    fn individual_stop_keeps_other_compose_services_unaddressed() {
        let tokens = tokenize_command("docker compose up -d database").expect("parse command");
        assert_eq!(service_names(&tokens[3..]), vec!["database"]);

        let tokens = tokenize_command("docker compose up -d backend proxy").expect("parse command");
        assert_eq!(service_names(&tokens[3..]), vec!["backend", "proxy"]);
    }

    #[test]
    fn respects_compose_flags_and_service_scope() {
        assert!(!targets_entire_project("docker compose up -d api"));
        assert!(is_compose_up(
            "docker compose --progress plain --env-file dev.env up -d api"
        ));
        assert!(is_compose_up("docker compose --ansi never up api"));
        assert!(is_compose_up(
            "docker compose --profile dev --project-directory . up api"
        ));
        assert_eq!(
            service_names(&tokenize_command("--watch --wait -d api").unwrap()),
            ["api"]
        );
        assert!(is_compose_up(
            "docker compose -p up up --wait-timeout 30 db"
        ));
        assert!(!is_compose_up("docker compose logs up"));
        assert!(!targets_entire_project(
            "docker compose up --wait-timeout 30 db"
        ));
        assert!(targets_entire_project(
            "docker compose up --wait-timeout 30"
        ));
    }
}
