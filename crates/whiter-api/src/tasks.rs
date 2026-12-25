//! Long operations that outlive the request that started them, such as copies and downloads.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Json;
use axum::http::StatusCode;
use chrono::Utc;
use serde::Serialize;
use serde_json::Value;
use tracing::error;
use uuid::Uuid;
use whiter_migrate::Progress;

use crate::audit::AuditScope;
use crate::error::ApiError;
use crate::runtime::detached;

/// Finished tasks beyond this number are forgotten, oldest first.
const MAX_FINISHED: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskState {
    Running,
    Completed,
    Failed,
}

/// Lost on restart, like the operation itself.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Task {
    pub(crate) id: Uuid,
    /// Host that runs it.
    node: String,
    /// The audited action.
    action: String,
    /// `*` for operations that affect the whole host.
    pub(crate) project_id: String,
    target: String,
    pub(crate) state: TaskState,
    /// Progress of the current step. Zero while the operation cannot tell.
    done_bytes: u64,
    total_bytes: u64,
    error: Option<String>,
    result: Option<Value>,
    created_utc: String,
    finished_utc: Option<String>,
}

struct Entry {
    task: Task,
    progress: Arc<Progress>,
}

impl Entry {
    fn snapshot(&self) -> Task {
        Task {
            done_bytes: self.progress.done(),
            total_bytes: self.progress.total(),
            ..self.task.clone()
        }
    }
}

#[derive(Default)]
pub(crate) struct Tasks {
    /// Oldest first.
    entries: Mutex<VecDeque<Entry>>,
}

impl Tasks {
    fn entries(&self) -> std::sync::MutexGuard<'_, VecDeque<Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Newest first.
    pub(crate) fn list(&self) -> Vec<Task> {
        self.entries().iter().rev().map(Entry::snapshot).collect()
    }

    pub(crate) fn get(&self, id: Uuid) -> Option<Task> {
        let entries = self.entries();
        let entry = entries.iter().find(|entry| entry.task.id == id);
        entry.map(Entry::snapshot)
    }

    fn begin(&self, scope: &AuditScope) -> (Task, Arc<Progress>) {
        let progress = Arc::new(Progress::default());
        let draft = scope.draft();
        let task = Task {
            id: Uuid::new_v4(),
            node: scope.node().to_owned(),
            action: draft.action.clone(),
            project_id: draft.project_id.clone(),
            target: draft.target.clone(),
            state: TaskState::Running,
            done_bytes: 0,
            total_bytes: 0,
            error: None,
            result: None,
            created_utc: Utc::now().to_rfc3339(),
            finished_utc: None,
        };
        self.entries().push_back(Entry {
            task: task.clone(),
            progress: Arc::clone(&progress),
        });
        (task, progress)
    }

    fn finish(&self, id: Uuid, result: Result<Value, String>) {
        let mut entries = self.entries();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.task.id == id) {
            let task = &mut entry.task;
            task.finished_utc = Some(Utc::now().to_rfc3339());
            match result {
                Ok(value) => {
                    task.state = TaskState::Completed;
                    task.result = Some(value);
                }
                Err(message) => {
                    task.state = TaskState::Failed;
                    task.error = Some(message);
                }
            }
        }
        let is_finished = |entry: &Entry| entry.task.state != TaskState::Running;
        let mut excess = entries
            .iter()
            .filter(|entry| is_finished(entry))
            .count()
            .saturating_sub(MAX_FINISHED);
        entries.retain(|entry| {
            let is_dropped = excess > 0 && is_finished(entry);
            excess -= usize::from(is_dropped);
            !is_dropped
        });
    }

    /// Runs `operation` in the background and records its end in the task and the audit log.
    pub(crate) fn spawn<T, F>(
        self: &Arc<Self>,
        scope: AuditScope,
        operation: impl FnOnce(Arc<Progress>) -> F,
    ) -> (StatusCode, Json<Task>)
    where
        T: Serialize + Send + 'static,
        F: Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        let (task, progress) = self.begin(&scope);
        let operation = operation(progress);
        let tasks = Arc::clone(self);
        let id = task.id;
        tokio::spawn(async move {
            // `detached` turns a panic into an error, so that every task ends.
            let result = scope.finish(detached(operation).await);
            let result = result.and_then(|value| {
                serde_json::to_value(value).map_err(|err| ApiError::Internal(err.to_string()))
            });
            tasks.finish(
                id,
                result.map_err(|err| {
                    if let ApiError::Internal(detail) = &err {
                        error!(task = %id, error = %detail, "background operation failed");
                    }
                    err.public_message().to_owned()
                }),
            );
        });
        (StatusCode::ACCEPTED, Json(task))
    }
}
