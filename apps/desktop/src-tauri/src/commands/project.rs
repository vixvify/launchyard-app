use crate::error::{AppError, AppResult};
use crate::models::{Project, ProjectInput, ProjectReorderInput};
use crate::services::{process_service, project_service};
use crate::state::AppState;
use tauri::{AppHandle, State};

#[tauri::command]
pub fn get_projects(state: State<'_, AppState>) -> AppResult<Vec<Project>> {
    project_service::get_projects(&state)
}

#[tauri::command]
pub fn get_project(project_id: String, state: State<'_, AppState>) -> AppResult<Project> {
    project_service::get_project(&state, &project_id)
}

#[tauri::command]
pub fn add_project(input: ProjectInput, state: State<'_, AppState>) -> AppResult<Project> {
    project_service::add_project(&state, input)
}

#[tauri::command]
pub async fn update_project(
    project_id: String,
    input: ProjectInput,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<Project> {
    let state = (*state).clone();
    tauri::async_runtime::spawn_blocking(move || {
        let lock = state.project_lock(&project_id)?;
        let _operation = process_service::lock_operations(&lock)?;
        let existing = project_service::get_project(&state, &project_id)?;
        project_service::validate_update(&existing, &input)?;
        let affected = affected_services(&existing, &input);
        process_service::stop_for_edit(&app, &state, &project_id, &affected)?;
        let saved = project_service::update_project(&state, &project_id, input)?;
        process_service::clear_service_runtime(&state, &project_id, &affected);
        Ok(saved)
    })
    .await
    .map_err(|error| AppError::CommandFailed {
        command: "update project".into(),
        message: error.to_string(),
    })?
}

#[tauri::command]
pub async fn remove_project(
    project_id: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<()> {
    let state = (*state).clone();
    tauri::async_runtime::spawn_blocking(move || {
        let lock = state.project_lock(&project_id)?;
        let _operation = process_service::lock_operations(&lock)?;
        let project = project_service::get_project(&state, &project_id)?;
        let affected: Vec<_> = project
            .services
            .iter()
            .map(|service| service.id.as_str())
            .collect();
        process_service::stop_for_edit(&app, &state, &project_id, &affected)?;
        project_service::remove_project(&state, &project_id)?;
        process_service::clear_service_runtime(&state, &project_id, &affected);
        Ok(())
    })
    .await
    .map_err(|error| AppError::CommandFailed {
        command: "remove project".into(),
        message: error.to_string(),
    })?
}

#[tauri::command]
pub fn reorder_projects(
    input: ProjectReorderInput,
    state: State<'_, AppState>,
) -> AppResult<Vec<Project>> {
    project_service::reorder_projects(&state, input)
}

fn affected_services<'a>(project: &'a Project, input: &ProjectInput) -> Vec<&'a str> {
    let services = input.services.as_deref().unwrap_or_default();
    project
        .services
        .iter()
        .filter(|current| {
            if project.path != input.path.trim() {
                return true;
            }
            let Some(next) = services
                .iter()
                .find(|next| next.id.as_deref() == Some(&current.id))
            else {
                return true;
            };
            current.command != next.command.trim()
                || current.cwd.as_deref()
                    != next
                        .cwd
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                || current.port != next.port
        })
        .map(|service| service.id.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_change_does_not_require_stopping_running_services() {
        let existing: Project = serde_json::from_str(r#"{"id":"p","name":"Demo","path":"dir","services":[{"id":"a","name":"API","command":"node api"}]}"#).unwrap();
        let mut input: ProjectInput =
            serde_json::from_value(serde_json::to_value(&existing).unwrap()).unwrap();
        input.services.as_mut().unwrap()[0].build_command = Some("docker build .".into());
        assert!(affected_services(&existing, &input).is_empty());
        input.services.as_mut().unwrap()[0].command = "node new-api".into();
        assert_eq!(affected_services(&existing, &input), ["a"]);
    }
}
