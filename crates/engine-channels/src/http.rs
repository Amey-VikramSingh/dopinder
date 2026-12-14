//! The HTTP API, so a website, an app or another system can use a project's
//! agents and workflows. Also serves a small chat page at `/` for demos.
//!
//! ```text
//! GET  /health
//! GET  /api/project                      name, agents, workflows
//! POST /api/agents/{agent}/chat          {"message": "...", "session_id": "..."?}
//! POST /api/workflows/{workflow}/runs    {"inputs": {"message": "..."}}
//! GET  /api/runs                         recent runs (newest first)
//! GET  /api/runs/{id}
//! POST /api/runs/{id}/approve            {"approved": true, "note": "..."}
//! ```
//!
//! Every `/api` route needs `Authorization: Bearer <token>` when a token is
//! set. The server refuses to listen beyond this computer without one.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use engine_flow::{FlowError, RunRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use crate::sessions::{ChatError, Sessions};

const CHAT_PAGE: &str = include_str!("chat.html");

#[derive(Clone)]
struct AppState {
    sessions: Arc<Sessions>,
    token: Option<Arc<str>>,
}

/// The routes, ready to serve. `token` = None means no login (only allowed
/// on this computer; see [`serve`]).
pub fn router(sessions: Arc<Sessions>, token: Option<String>) -> Router {
    let state = AppState {
        sessions,
        token: token.filter(|t| !t.trim().is_empty()).map(Arc::from),
    };
    let api = Router::new()
        .route("/project", get(project))
        .route("/agents/{agent}/chat", post(chat))
        .route("/workflows/{workflow}/runs", post(start_run))
        .route("/runs", get(list_runs))
        .route("/runs/{id}", get(get_run))
        .route("/runs/{id}/approve", post(approve_run))
        .layer(middleware::from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route("/", get(|| async { Html(CHAT_PAGE) }))
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .nest("/api", api)
        .with_state(state)
}

/// Listen on `address` until the process stops.
pub async fn serve(
    sessions: Arc<Sessions>,
    address: SocketAddr,
    token: Option<String>,
) -> std::io::Result<()> {
    let has_token = token.as_ref().is_some_and(|t| !t.trim().is_empty());
    if !address.ip().is_loopback() && !has_token {
        return Err(std::io::Error::other(
            "set a token before listening beyond this computer \
             (otherwise anyone on the network could use the agents and run up the bill)",
        ));
    }
    let listener = tokio::net::TcpListener::bind(address).await?;
    info!(%address, "HTTP API listening");
    axum::serve(listener, router(sessions, token)).await
}

async fn require_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if let Some(expected) = &state.token {
        let given = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or("");
        if !same_secret(given.trim(), expected) {
            return error(StatusCode::UNAUTHORIZED, "missing or wrong token");
        }
    }
    next.run(request).await
}

/// Compare without stopping at the first difference, so response timing
/// doesn't leak how much of a guess was right.
fn same_secret(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    let mut difference = a.len() ^ b.len();
    for (index, byte) in b.iter().enumerate() {
        difference |= (a.get(index).copied().unwrap_or(0) ^ byte) as usize;
    }
    difference == 0
}

fn error(status: StatusCode, message: impl ToString) -> Response {
    (status, Json(json!({ "error": message.to_string() }))).into_response()
}

fn flow_error(err: FlowError) -> Response {
    let status = match &err {
        FlowError::UnknownAgent(_) | FlowError::UnknownWorkflow(_) | FlowError::UnknownRun(_) => {
            StatusCode::NOT_FOUND
        }
        FlowError::Input(_) => StatusCode::BAD_REQUEST,
        FlowError::NotWaiting(_) => StatusCode::CONFLICT,
        _ => {
            warn!(%err, "request failed");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    error(status, err)
}

#[derive(Serialize)]
struct Named {
    name: String,
    description: String,
}

async fn project(State(state): State<AppState>) -> Json<Value> {
    let project = state.sessions.kit().project();
    // Agents nobody else calls (the front doors) first, then helpers.
    let is_helper = |name: &str| {
        project
            .agents
            .values()
            .any(|a| a.agents.iter().any(|h| h == name))
    };
    let mut ordered: Vec<_> = project.agents.values().collect();
    ordered.sort_by_key(|a| is_helper(&a.name));
    let agents: Vec<Named> = ordered
        .into_iter()
        .map(|a| Named {
            name: a.name.clone(),
            description: a.description.clone(),
        })
        .collect();
    let workflows: Vec<Value> = project
        .workflows
        .values()
        .map(|w| {
            json!({
                "name": w.name,
                "description": w.description,
                "inputs": w.inputs.iter().map(|i| json!({"name": i.name, "description": i.description, "required": i.required})).collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(json!({
        "name": project.info.name,
        "description": project.info.description,
        "agents": agents,
        "workflows": workflows,
    }))
}

#[derive(Deserialize)]
struct ChatBody {
    message: String,
    session_id: Option<String>,
}

async fn chat(
    State(state): State<AppState>,
    Path(agent): Path<String>,
    Json(body): Json<ChatBody>,
) -> Response {
    match state
        .sessions
        .chat(&agent, body.session_id.as_deref(), &body.message)
        .await
    {
        Ok(reply) => Json(reply).into_response(),
        Err(err) => {
            let status = match &err {
                ChatError::BadRequest(_) => StatusCode::BAD_REQUEST,
                ChatError::UnknownAgent(_) => StatusCode::NOT_FOUND,
                ChatError::TooMany => StatusCode::TOO_MANY_REQUESTS,
                ChatError::Failed(_) => {
                    warn!(%err, %agent, "chat failed");
                    StatusCode::BAD_GATEWAY
                }
            };
            error(status, err)
        }
    }
}

#[derive(Deserialize)]
struct RunBody {
    #[serde(default)]
    inputs: Map<String, Value>,
}

async fn start_run(
    State(state): State<AppState>,
    Path(workflow): Path<String>,
    Json(body): Json<RunBody>,
) -> Response {
    run_response(state.sessions.kit().start(&workflow, body.inputs).await)
}

async fn list_runs(State(state): State<AppState>) -> Response {
    match state.sessions.kit().store().list() {
        Ok(runs) => Json(runs.into_iter().take(100).collect::<Vec<_>>()).into_response(),
        Err(err) => flow_error(err),
    }
}

async fn get_run(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    run_response(state.sessions.kit().store().load(&id))
}

#[derive(Deserialize)]
struct ApproveBody {
    approved: bool,
    #[serde(default)]
    note: String,
}

async fn approve_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ApproveBody>,
) -> Response {
    run_response(
        state
            .sessions
            .kit()
            .approve(&id, body.approved, &body.note)
            .await,
    )
}

fn run_response(result: Result<RunRecord, FlowError>) -> Response {
    match result {
        Ok(run) => Json(run).into_response(),
        Err(err) => flow_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_compare_exactly() {
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abd", "abc"));
        assert!(!same_secret("ab", "abc"));
        assert!(!same_secret("abcd", "abc"));
        assert!(!same_secret("", "abc"));
    }
}
