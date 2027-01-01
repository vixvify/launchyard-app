use crate::error::{AppError, AppResult};
use crate::services::process_service::tokenize_command;
use crate::services::process_tree;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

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

pub fn is_running(command: &str, cwd: &Path) -> AppResult<bool> {
    Ok(!running_services(command, cwd)?.is_empty())
}

pub fn requested_services_running(command: &str, cwd: &Path) -> AppResult<bool> {
    let tokens = tokenize_command(command)?;
    let (_, up) =
        compose_indices(&tokens).ok_or_else(|| AppError::InvalidCommand(command.into()))?;
    let requested = service_names(&tokens[up + 1..]);
    let running = running_services(command, cwd)?;
    Ok(!running.is_empty() && requested.iter().all(|name| running.contains(name)))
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

pub fn logs(command: &str, cwd: &Path) -> AppResult<Output> {
    let output = run_compose(command, cwd, ComposeAction::Logs)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(command_error(command, &output))
    }
}

pub fn start(command: &str, cwd: &Path) -> AppResult<()> {
    let output = run_compose(command, cwd, ComposeAction::Start)?;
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
        if !is_running(command, cwd)? {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    let kill_output = run_compose(command, cwd, ComposeAction::Kill)?;
    if !kill_output.status.success() {
        return Err(command_error(command, &kill_output));
    }

    for _ in 0..10 {
        if !is_running(command, cwd)? {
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
    process_tree::capture(&mut process, Duration::from_secs(timeout)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::DockerNotAvailable(error.to_string())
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
