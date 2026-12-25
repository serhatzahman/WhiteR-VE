//! Progress and outcome of background operations, on whichever host they run.

use axum::Json;
use axum::extract::{Path, State};
use serde_json::Value;
use uuid::Uuid;

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::AskedAs;
use crate::error::ApiError;

fn encode(task: impl serde::Serialize) -> Result<Value, ApiError> {
    serde_json::to_value(task).map_err(|err| ApiError::Internal(err.to_string()))
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
    asked: AskedAs,
) -> Result<Json<Vec<Value>>, ApiError> {
    let mut own = state.runtime.tasks.list();
    own.retain(|task| auth.can_access_project(&task.project_id));
    let mut tasks = own
        .into_iter()
        .map(encode)
        .collect::<Result<Vec<Value>, _>>()?;
    let others = state.ask_others(&asked, "/api/v1/tasks").await;
    if !others.is_empty() {
        let lists = others.into_iter().filter_map(|(_, answer)| match answer {
            Value::Array(tasks) => Some(tasks),
            _ => None,
        });
        tasks.extend(lists.flatten());
        let created = |task: &Value| {
            let text = task.get("created_utc").and_then(Value::as_str);
            text.unwrap_or_default().to_owned()
        };
        tasks.sort_by_key(|task| std::cmp::Reverse(created(task)));
    }
    Ok(Json(tasks))
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
    asked: AskedAs,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    if let Some(task) = state.runtime.tasks.get(id) {
        if auth.can_access_project(&task.project_id) {
            return encode(task).map(Json);
        }
    } else {
        let path = format!("/api/v1/tasks/{id}");
        let others = state.ask_others(&asked, &path).await;
        if let Some((_, task)) = others.into_iter().next() {
            return Ok(Json(task));
        }
    }
    Err(ApiError::NotFound(format!("task {id} not found")))
}
