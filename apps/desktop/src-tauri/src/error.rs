use serde::Serialize;
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Serialize)]
pub struct ServiceFailure {
    pub service: String,
    pub error: AppError,
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error("Project not found: {0}")]
    ProjectNotFound(String),
    #[error("Service not found: {0}")]
    ServiceNotFound(String),
    #[error("A project name is required.")]
    InvalidProjectName,
    #[error("{0}")]
    InvalidProjectPath(String),
    #[error("Every service needs a name and command.")]
    InvalidService,
    #[error("Port {0} is already being used.")]
    PortInUse(u16),
    #[error("Process is still stopping.")]
    ProcessStillStopping,
    #[error("Docker is not available: {0}")]
    DockerNotAvailable(String),
    #[error("Executable not found on PATH: {0}")]
    MissingExecutable(String),
    #[error("Some service actions failed.")]
    ServiceFailures(Vec<ServiceFailure>),
    #[error("Command failed: {command}. {message}")]
    CommandFailed { command: String, message: String },
    #[error("Invalid command: {0}")]
    InvalidCommand(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("Storage error: {0}")]
    Storage(String),
}

impl AppError {
    // Don't classify arbitrary command arguments as if they were diagnostic text.
    pub fn reason(&self) -> String {
        match self {
            Self::CommandFailed { message, .. } => message.clone(),
            _ => self.to_string(),
        }
    }
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct ErrorPayload<'a> {
            code: &'a str,
            message: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            failures: Option<&'a [ServiceFailure]>,
        }

        let code = match self {
            Self::ProjectNotFound(_) => "project_not_found",
            Self::ServiceNotFound(_) => "service_not_found",
            Self::InvalidProjectName | Self::InvalidProjectPath(_) => "invalid_project",
            Self::InvalidService => "invalid_service",
            Self::InvalidCommand(_) => "invalid_command",
            Self::PortInUse(_) => "port_in_use",
            Self::ProcessStillStopping => "process_still_stopping",
            Self::DockerNotAvailable(_) => "docker_not_available",
            Self::MissingExecutable(_) => "missing_executable",
            Self::ServiceFailures(_) => "service_failures",
            Self::CommandFailed { .. } => "command_failed",
            Self::Io(_) => "io_error",
            Self::Storage(_) => "storage_error",
        };

        ErrorPayload {
            code,
            message: self.reason(),
            failures: match self {
                Self::ServiceFailures(items) => Some(items),
                _ => None,
            },
        }
        .serialize(serializer)
    }
}

impl From<std::io::Error> for AppError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(value: serde_json::Error) -> Self {
        Self::Storage(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_errors_keep_service_context_without_echoing_arguments() {
        let error = AppError::ServiceFailures(vec![
            ServiceFailure {
                service: "Web".into(),
                error: AppError::PortInUse(3000),
            },
            ServiceFailure {
                service: "API".into(),
                error: AppError::CommandFailed {
                    command: "run --private-argument".into(),
                    message: "Process exited (exit code: 2).".into(),
                },
            },
        ]);
        let payload = serde_json::to_value(error).unwrap();
        assert_eq!(payload["failures"][0]["error"]["code"], "port_in_use");
        assert_eq!(payload["failures"][1]["service"], "API");
        assert!(!payload.to_string().contains("private-argument"));
    }
}
