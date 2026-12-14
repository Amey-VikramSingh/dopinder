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
    /// Chat (and project info) open to anyone, e.g. a public demo page.
    public_chat: bool,
    /// No token and reachable from outside: admin routes are switched off.
    admin_locked: bool,
}

/// How the server is opened up.
#[derive(Debug, Clone, Default)]
pub struct ServeOptions {
    /// Bearer token for the API. Required to listen beyond this computer,
    /// unless `public_chat` is on (then only chat is open, nothing else).
    pub token: Option<String>,
    /// Let anyone chat (per-conversation limits still apply). Workflows,
    /// runs and approvals stay behind the token, or off if there is none.
    pub public_chat: bool,
}

/// The routes, ready to serve. `token` = None means no login (only allowed
/// on this computer; see [`serve`]).
pub fn router(sessions: Arc<Sessions>, token: Option<String>) -> Router {
    router_with(
        sessions,
        ServeOptions {
            token,
            public_chat: false,
        },
        false,
    )
}

fn router_with(sessions: Arc<Sessions>, options: ServeOptions, admin_locked: bool) -> Router {
    let state = AppState {
        sessions,
        token: options
            .token
            .filter(|t| !t.trim().is_empty())
            .map(Arc::from),
        public_chat: options.public_chat,
        admin_locked,
    };
    let chat = Router::new()
        .route("/project", get(project))
        .route("/agents/{agent}/chat", post(chat))
        .layer(middleware::from_fn_with_state(state.clone(), chat_guard));
    let admin = Router::new()
        .route("/workflows/{workflow}/runs", post(start_run))
        .route("/runs", get(list_runs))
        .route("/runs/{id}", get(get_run))
        .route("/runs/{id}/approve", post(approve_run))
        .layer(middleware::from_fn_with_state(state.clone(), admin_guard));
    Router::new()
        .route("/", get(|| async { Html(CHAT_PAGE) }))
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .nest("/api", chat.merge(admin))
        .with_state(state)
}

/// Listen on `address` until the process stops.
pub async fn serve(
    sessions: Arc<Sessions>,
    address: SocketAddr,
    token: Option<String>,
) -> std::io::Result<()> {
    serve_with(
        sessions,
        address,
        ServeOptions {
            token,
            public_chat: false,
        },
    )
    .await
}

/// Like [`serve`], with a public chat option.
pub async fn serve_with(
    sessions: Arc<Sessions>,
    address: SocketAddr,
    options: ServeOptions,
) -> std::io::Result<()> {
    let has_token = options.token.as_ref().is_some_and(|t| !t.trim().is_empty());
    let outside = !address.ip().is_loopback();
    if outside && !has_token && !options.public_chat {
        return Err(std::io::Error::other(
            "set a token before listening beyond this computer \
             (otherwise anyone on the network could use the agents and run up the bill)",
        ));
    }
    let listener = tokio::net::TcpListener::bind(address).await?;
    info!(%address, public_chat = options.public_chat, "HTTP API listening");
    axum::serve(
        listener,
        router_with(sessions, options, outside && !has_token),
    )
    .await
}

/// Chat is open when `public_chat` is on; otherwise it needs the token.
async fn chat_guard(
    state: State<AppState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if state.public_chat {
        return next.run(request).await;
    }
    require_token(state, headers, request, next).await
}

/// Workflows and approvals: the token, or switched off on a public server.
async fn admin_guard(
    state: State<AppState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if state.token.is_none() && state.admin_locked {
        return error(
            StatusCode::FORBIDDEN,
            "this route is switched off on a public server without AGENTKIT_TOKEN",
        );
    }
    require_token(state, headers, request, next).await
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
                    if state.public_chat {
                        // Visitors don't need (or get to see) setup details.
                        return error(
                            StatusCode::BAD_GATEWAY,
                            "Sorry, the assistant couldn't answer just now. Please try again in a minute.",
                        );
                    }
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

    mod public_demo {
        use std::{fs, path::Path};

        use axum::{
            body::Body,
            http::{Request, StatusCode},
        };
        use engine_core::{Brain, Message, testing::ScriptedBrain};
        use engine_flow::{Kit, Project};
        use tower::ServiceExt;

        use super::super::*;
        use crate::sessions::{SessionLimits, Sessions};

        fn project(root: &Path) {
            let write = |file: &str, text: &str| {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            };
            write("project.toml", "name = \"Demo\"\n");
            write(
                "agents/desk.toml",
                "description = \"Desk\"\ninstructions = \"Hi.\"\n",
            );
            write(
                "workflows/w.toml",
                "[[steps]]\nid = \"a\"\ntype = \"template\"\ntext = \"x\"\n",
            );
        }

        async fn status(app: &Router, method: &str, uri: &str, token: Option<&str>) -> StatusCode {
            let mut request = Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json");
            if let Some(token) = token {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            let body = if method == "POST" {
                Body::from(r#"{"message":"hi","inputs":{}}"#)
            } else {
                Body::empty()
            };
            app.clone()
                .oneshot(request.body(body).unwrap())
                .await
                .unwrap()
                .status()
        }

        fn app(dir: &Path, token: Option<&str>, admin_locked: bool) -> Router {
            project(dir);
            let brain = ScriptedBrain::new(vec![
                Message::assistant("hello"),
                Message::assistant("hello"),
            ]);
            let kit = Kit::builder(Project::load(dir).unwrap())
                .brains(move |_| Ok(Box::new(brain.clone()) as Box<dyn Brain>))
                .build();
            let sessions = Arc::new(Sessions::new(kit, SessionLimits::default()));
            router_with(
                sessions,
                ServeOptions {
                    token: token.map(str::to_string),
                    public_chat: true,
                },
                admin_locked,
            )
        }

        #[tokio::test]
        async fn anyone_can_chat_but_admin_routes_are_off() {
            let dir = tempfile::tempdir().unwrap();
            let app = app(dir.path(), None, true);
            assert_eq!(
                status(&app, "GET", "/api/project", None).await,
                StatusCode::OK
            );
            assert_eq!(
                status(&app, "POST", "/api/agents/desk/chat", None).await,
                StatusCode::OK
            );
            assert_eq!(
                status(&app, "GET", "/api/runs", None).await,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                status(&app, "POST", "/api/workflows/w/runs", None).await,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                status(&app, "POST", "/api/runs/x/approve", None).await,
                StatusCode::FORBIDDEN
            );
        }

        #[tokio::test]
        async fn with_a_token_admin_routes_need_it() {
            let dir = tempfile::tempdir().unwrap();
            let app = app(dir.path(), Some("s3cret"), true);
            assert_eq!(
                status(&app, "POST", "/api/agents/desk/chat", None).await,
                StatusCode::OK
            );
            assert_eq!(
                status(&app, "GET", "/api/runs", None).await,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                status(&app, "GET", "/api/runs", Some("s3cret")).await,
                StatusCode::OK
            );
        }

        #[tokio::test]
        async fn a_public_server_needs_a_token_unless_chat_is_public() {
            let dir = tempfile::tempdir().unwrap();
            project(dir.path());
            let kit = Kit::builder(Project::load(dir.path()).unwrap()).build();
            let sessions = Arc::new(Sessions::new(kit, SessionLimits::default()));
            let err = serve_with(
                sessions,
                "0.0.0.0:0".parse().unwrap(),
                ServeOptions::default(),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("set a token"));
        }
    }
}
