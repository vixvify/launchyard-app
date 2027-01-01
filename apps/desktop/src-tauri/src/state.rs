use crate::error::{AppError, AppResult};
use crate::models::{Project, ServiceLogEntry, ServiceRuntimeState};
use crate::services::process_tree::ProcessTree;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct ManagedProcess {
    pub child: Arc<Mutex<Child>>,
    pub tree: ProcessTree,
}

pub struct AppStateData {
    pub project_file: PathBuf,
    pub projects: Vec<Project>,
    pub processes: HashMap<String, ManagedProcess>,
    pub runtime: HashMap<String, ServiceRuntimeState>,
    pub logs: HashMap<String, Vec<ServiceLogEntry>>,
    pub log_sessions: HashMap<String, String>,
    pub detected_ports: HashMap<String, u16>,
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<Mutex<AppStateData>>,
    operations: Arc<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>>,
}

impl AppState {
    pub fn load(project_file: PathBuf) -> AppResult<Self> {
        let projects = if project_file.exists() {
            let contents = std::fs::read_to_string(&project_file)?;
            serde_json::from_str(&contents)?
        } else {
            Vec::new()
        };

        if let Some(parent) = project_file.parent() {
            std::fs::create_dir_all(parent)?;
        }

        Ok(Self {
            operations: Arc::default(),
            inner: Arc::new(Mutex::new(AppStateData {
                project_file,
                projects,
                processes: HashMap::new(),
                runtime: HashMap::new(),
                logs: HashMap::new(),
                log_sessions: HashMap::new(),
                detected_ports: HashMap::new(),
            })),
        })
    }

    pub fn project_lock(&self, id: &str) -> AppResult<Arc<Mutex<()>>> {
        let mut locks = self
            .operations
            .lock()
            .map_err(|_| AppError::Storage("Operation lock poisoned.".into()))?;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(std::sync::Weak::upgrade) {
            return Ok(lock);
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.into(), Arc::downgrade(&lock));
        Ok(lock)
    }

    pub fn edit_projects<T>(
        &self,
        edit: impl FnOnce(&mut Vec<Project>) -> AppResult<T>,
    ) -> AppResult<T> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AppError::Storage("State lock poisoned.".into()))?;
        let mut projects = guard.projects.clone();
        let result = edit(&mut projects)?;
        let contents = serde_json::to_string_pretty(&projects)?;
        let temporary = guard
            .project_file
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            writeln!(file, "{contents}")?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, &guard.project_file)
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temporary);
            return Err(AppError::Storage(error.to_string()));
        }
        guard.projects = projects;
        Ok(result)
    }
}

pub fn key(project_id: &str, service_id: &str) -> String {
    format!("{project_id}:{service_id}")
}
