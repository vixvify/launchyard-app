use crate::error::{AppError, AppResult};
use crate::models::{Project, ProjectInput, ProjectReorderInput, Service, ServiceInput};
use crate::state::AppState;
use std::path::Path;
use uuid::Uuid;

pub fn get_projects(state: &AppState) -> AppResult<Vec<Project>> {
    let guard = state
        .inner
        .lock()
        .map_err(|_| AppError::Storage("State lock poisoned.".into()))?;
    Ok(guard.projects.clone())
}

pub fn get_project(state: &AppState, project_id: &str) -> AppResult<Project> {
    let guard = state
        .inner
        .lock()
        .map_err(|_| AppError::Storage("State lock poisoned.".into()))?;
    guard
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .cloned()
        .ok_or_else(|| AppError::ProjectNotFound(project_id.into()))
}

pub fn add_project(state: &AppState, input: ProjectInput) -> AppResult<Project> {
    let project = normalize_project(input, None)?;
    state.edit_projects(|projects| {
        projects.push(project.clone());
        Ok(project)
    })
}

pub fn update_project(
    state: &AppState,
    project_id: &str,
    input: ProjectInput,
) -> AppResult<Project> {
    state.edit_projects(|projects| {
        let current = projects
            .iter_mut()
            .find(|candidate| candidate.id == project_id)
            .ok_or_else(|| AppError::ProjectNotFound(project_id.into()))?;
        let updated = normalize_project(input, Some(current))?;
        *current = updated.clone();
        Ok(updated)
    })
}

pub fn validate_update(existing: &Project, input: &ProjectInput) -> AppResult<()> {
    normalize_project(input.clone(), Some(existing)).map(|_| ())
}

pub fn remove_project(state: &AppState, project_id: &str) -> AppResult<()> {
    state.edit_projects(|projects| {
        let index = projects
            .iter()
            .position(|project| project.id == project_id)
            .ok_or_else(|| AppError::ProjectNotFound(project_id.into()))?;
        projects.remove(index);
        Ok(())
    })
}

pub fn reorder_projects(state: &AppState, input: ProjectReorderInput) -> AppResult<Vec<Project>> {
    state.edit_projects(|projects| {
        if input.project_ids.len() != projects.len() {
            return Err(AppError::Storage(
                "Project reorder must include every project exactly once.".into(),
            ));
        }

        let mut reordered = Vec::with_capacity(projects.len());
        for project_id in input.project_ids {
            let project = projects
                .iter()
                .find(|project| project.id == project_id)
                .cloned()
                .ok_or_else(|| AppError::ProjectNotFound(project_id.clone()))?;
            if reordered
                .iter()
                .any(|candidate: &Project| candidate.id == project.id)
            {
                return Err(AppError::Storage(
                    "Project reorder contains a duplicate project.".into(),
                ));
            }
            reordered.push(project);
        }

        *projects = reordered.clone();
        Ok(reordered)
    })
}

fn normalize_project(input: ProjectInput, existing: Option<&Project>) -> AppResult<Project> {
    let name = input.name.trim().to_string();
    let path = input.path.trim().to_string();
    if name.is_empty() {
        return Err(AppError::InvalidProjectName);
    }
    if path.is_empty() {
        return Err(AppError::InvalidProjectPath(
            "A project path is required.".into(),
        ));
    }
    if !Path::new(&path).is_dir() {
        return Err(AppError::InvalidProjectPath(format!(
            "Project directory does not exist: {path}"
        )));
    }

    let existing_services = existing.map(|project| &project.services);
    let services = input
        .services
        .unwrap_or_default()
        .into_iter()
        .map(|service| normalize_service(service, existing_services))
        .collect::<AppResult<Vec<_>>>()?;
    if services
        .iter()
        .map(|service| &service.id)
        .collect::<std::collections::HashSet<_>>()
        .len()
        != services.len()
    {
        return Err(AppError::InvalidService);
    }
    Ok(Project {
        id: existing
            .map(|project| project.id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        name,
        path,
        services,
    })
}

fn normalize_service(input: ServiceInput, existing: Option<&Vec<Service>>) -> AppResult<Service> {
    let name = input.name.trim().to_string();
    let command = input.command.trim().to_string();
    if name.is_empty() || command.is_empty() || input.port == Some(0) {
        return Err(AppError::InvalidService);
    }
    let id = input
        .id
        .filter(|id| {
            existing
                .map(|services| services.iter().any(|service| service.id == *id))
                .unwrap_or(false)
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    Ok(Service {
        id,
        name,
        command,
        build_command: input
            .build_command
            .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string())),
        cwd: input
            .cwd
            .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string())),
        port: input.port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use std::fs;

    #[test]
    fn project_crud_and_order_are_persisted() {
        let test_dir = std::env::temp_dir().join(format!("devdeck-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&test_dir).expect("create test directory");
        let state = AppState::load(test_dir.join("projects.json")).expect("load state");

        let first = add_project(
            &state,
            ProjectInput {
                name: "First".into(),
                path: test_dir.to_string_lossy().into_owned(),
                services: None,
            },
        )
        .expect("add first project");
        let second = add_project(
            &state,
            ProjectInput {
                name: "Second".into(),
                path: test_dir.to_string_lossy().into_owned(),
                services: None,
            },
        )
        .expect("add second project");

        let reordered = reorder_projects(
            &state,
            ProjectReorderInput {
                project_ids: vec![second.id.clone(), first.id.clone()],
            },
        )
        .expect("reorder projects");
        assert_eq!(reordered[0].id, second.id);

        let loaded = AppState::load(test_dir.join("projects.json")).expect("reload state");
        assert_eq!(
            get_projects(&loaded).expect("read projects")[0].id,
            second.id
        );

        remove_project(&loaded, &first.id).expect("remove first project");
        remove_project(&loaded, &second.id).expect("remove second project");
        fs::remove_dir_all(test_dir).expect("remove test directory");
    }

    #[test]
    fn rejects_missing_project_directory() {
        let state_file = std::env::temp_dir().join(format!("devdeck-test-{}.json", Uuid::new_v4()));
        let state = AppState::load(state_file.clone()).expect("load state");
        let result = add_project(
            &state,
            ProjectInput {
                name: "Missing".into(),
                path: state_file
                    .with_extension("missing")
                    .to_string_lossy()
                    .into_owned(),
                services: None,
            },
        );
        assert!(matches!(result, Err(AppError::InvalidProjectPath(_))));
        let _ = fs::remove_file(state_file);
    }

    #[test]
    fn failed_save_keeps_in_memory_configuration_unchanged() {
        let test_dir = std::env::temp_dir().join(format!("devdeck-test-{}", Uuid::new_v4()));
        let state_file = test_dir.join("projects.json");
        let state = AppState::load(state_file.clone()).expect("load state");
        fs::create_dir(&state_file).expect("block replacement with a directory");
        let result = add_project(
            &state,
            ProjectInput {
                name: "Not saved".into(),
                path: test_dir.to_string_lossy().into_owned(),
                services: None,
            },
        );
        assert!(matches!(result, Err(AppError::Storage(_))));
        assert!(get_projects(&state).expect("read projects").is_empty());
        fs::remove_dir(state_file).expect("remove blocker");
        fs::remove_dir(test_dir).expect("remove temp directory");
    }
}
