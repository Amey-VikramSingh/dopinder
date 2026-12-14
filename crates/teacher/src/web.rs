//! The demo web page: a small local server so the product can be shown in a
//! browser instead of a terminal. (The real dashboard comes later, in
//! TypeScript; this is just enough to demo.)
//!
//! ```text
//!   GET  /                              the page (web/index.html, built in)
//!   GET  /api/options                   which models are ready to use
//!   POST /api/papers  {request, brain}  make a paper; returns its questions
//!   GET  /api/papers/{id}/dpp.pdf       the question paper
//!   GET  /api/papers/{id}/answer-key.pdf
//! ```
//!
//! It listens on 127.0.0.1 only, so nothing outside this PC can reach it,
//! and API keys stay in this process: the browser never sees them.

use std::{
    future::IntoFuture,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path as UrlPath, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use engine_docs::TypstRenderer;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    brains::{self, BrainChoice},
    make,
    paper::{MAX_SETS, Paper, PaperSet},
    render::paper_file_name,
};

/// The page, built into the program.
const INDEX_HTML: &str = include_str!("../web/index.html");

/// The files a browser may ask for: the answer key and the question papers
/// we name ourselves. Anything else is refused.
fn is_allowed_file(name: &str) -> bool {
    name == "answer-key.pdf"
        || name == paper_file_name(None)
        || (0..MAX_SETS).any(|i| {
            let label = char::from(b'A' + i as u8).to_string();
            name == paper_file_name(Some(&label))
        })
}

struct AppState {
    renderer: TypstRenderer,
    /// Each paper gets a folder here, named by its id.
    output_root: PathBuf,
}

pub async fn serve(port: u16) -> Result<()> {
    let renderer = TypstRenderer::default();
    renderer.version().await?;
    let state = Arc::new(AppState {
        renderer,
        output_root: PathBuf::from("output").join("web"),
    });

    // "localhost" can mean 127.0.0.1 (IPv4) or ::1 (IPv6) depending on the
    // browser and Windows settings, so listen on both. Both are loopback
    // addresses: only this PC can connect.
    let app = router(state);
    let ipv4 = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| {
            format!(
                "port {port} is already in use. The demo may already be running: open \
                 http://localhost:{port} in your browser. Or start a second copy with \
                 --port {}",
                port + 1
            )
        })?;
    let ipv6 = tokio::net::TcpListener::bind((Ipv6Addr::LOCALHOST, port))
        .await
        .ok(); // fine to skip if IPv6 is switched off
    println!("Demo page: http://localhost:{port}  (Ctrl+C to stop)");

    match ipv6 {
        Some(ipv6) => {
            tokio::try_join!(
                axum::serve(ipv4, app.clone()).into_future(),
                axum::serve(ipv6, app).into_future(),
            )?;
        }
        None => axum::serve(ipv4, app).await?,
    }
    Ok(())
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/api/options", get(options))
        .route("/api/papers", post(create_paper))
        .route("/api/papers/{id}/{file}", get(download))
        .with_state(state)
}

#[derive(Serialize)]
struct Options {
    default_brain: &'static str,
    brains: Vec<BrainChoice>,
}

async fn options() -> Json<Options> {
    Json(Options {
        default_brain: brains::best_available(),
        brains: brains::demo_choices(),
    })
}

#[derive(Deserialize)]
struct CreatePaper {
    request: String,
    /// A `provider:model` spec; the best available one when missing.
    brain: Option<String>,
    /// How many versions (sets A-D); 1 when missing.
    sets: Option<usize>,
}

#[derive(Serialize)]
struct PaperReply {
    id: String,
    brain: String,
    paper: Paper,
    /// Each set with its questions and the link to its PDF.
    sets: Vec<SetReply>,
    notes: Vec<String>,
    seconds: f64,
    cost: String,
    answers_url: String,
}

#[derive(Serialize)]
struct SetReply {
    #[serde(flatten)]
    set: PaperSet,
    url: String,
}

async fn create_paper(
    State(state): State<Arc<AppState>>,
    Json(input): Json<CreatePaper>,
) -> Response {
    let request = input.request.trim();
    if request.is_empty() {
        return error(StatusCode::BAD_REQUEST, "Write what paper you want first.");
    }
    if request.chars().count() > 2_000 {
        return error(
            StatusCode::BAD_REQUEST,
            "That request is too long (2000 characters max).",
        );
    }
    let spec = input
        .brain
        .filter(|spec| !spec.trim().is_empty())
        .unwrap_or_else(|| brains::best_available().to_string());
    let brain = match brains::build_brain(&spec) {
        Ok(brain) => brain,
        Err(err) => return error(StatusCode::BAD_REQUEST, &format!("{err:#}")),
    };

    let set_count = input.sets.unwrap_or(1).clamp(1, MAX_SETS);

    let id = new_id();
    let folder = state.output_root.join(&id);
    match make::make_paper(request, set_count, brain.as_ref(), &state.renderer, &folder).await {
        Ok(made) => {
            let sets = made
                .sets
                .into_iter()
                .map(|set| SetReply {
                    url: format!("/api/papers/{id}/{}", paper_file_name(set.label.as_deref())),
                    set,
                })
                .collect();
            Json(PaperReply {
                answers_url: format!("/api/papers/{id}/answer-key.pdf"),
                id,
                brain: brain.name(),
                cost: make::describe_cost(&made.usage),
                paper: made.paper,
                sets,
                notes: made.notes,
                seconds: made.seconds,
            })
            .into_response()
        }
        Err(err) => error(StatusCode::BAD_GATEWAY, &format!("{err:#}")),
    }
}

async fn download(
    State(state): State<Arc<AppState>>,
    UrlPath((id, file)): UrlPath<(String, String)>,
) -> Response {
    // Only our own ids and file names: no "..", no slashes, nothing else on
    // the disk can be reached through this URL.
    if !is_valid_id(&id) || !is_allowed_file(&file) {
        return error(StatusCode::NOT_FOUND, "No such file.");
    }
    match tokio::fs::read(state.output_root.join(&id).join(&file)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/pdf"),
                // "inline" = show in the browser rather than download.
                (header::CONTENT_DISPOSITION, "inline"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => error(StatusCode::NOT_FOUND, "No such file."),
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `20261125-201128-4821`: sortable by time, unique enough for one PC.
fn new_id() -> String {
    let now = chrono::Local::now();
    let suffix = now.timestamp_subsec_nanos() % 10_000;
    format!("{}-{suffix:04}", now.format("%Y%m%d-%H%M%S"))
}

fn is_valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_digit() || c == '-')
}

/// Used by tests to point the server at a temp folder.
#[cfg(test)]
fn test_router(output_root: &std::path::Path) -> Router {
    router(Arc::new(AppState {
        renderer: TypstRenderer::default(),
        output_root: output_root.to_path_buf(),
    }))
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;

    async fn get(router: Router, uri: &str) -> (StatusCode, Vec<u8>) {
        let response = router
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 10_000_000).await.unwrap();
        (status, body.to_vec())
    }

    #[test]
    fn ids_are_safe_path_segments() {
        assert!(is_valid_id(&new_id()));
        assert!(!is_valid_id(".."));
        assert!(!is_valid_id("..\\..\\secrets"));
        assert!(!is_valid_id(""));
    }

    #[test]
    fn only_our_pdf_names_are_served() {
        for name in [
            "dpp.pdf",
            "answer-key.pdf",
            "dpp-set-A.pdf",
            "dpp-set-D.pdf",
        ] {
            assert!(is_allowed_file(name), "{name}");
        }
        for name in ["paper.json", "dpp-set-E.pdf", "dpp-set-..pdf", "../dpp.pdf"] {
            assert!(!is_allowed_file(name), "{name}");
        }
    }

    #[tokio::test]
    async fn serves_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let (status, body) = get(test_router(dir.path()), "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8(body).unwrap().contains("<html"));
    }

    #[tokio::test]
    async fn serves_a_made_pdf_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("20261125-120000-0001");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("dpp.pdf"), b"%PDF-test").unwrap();
        std::fs::write(folder.join("paper.json"), b"{}").unwrap();

        let router = test_router(dir.path());
        let (status, body) = get(router.clone(), "/api/papers/20261125-120000-0001/dpp.pdf").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"%PDF-test");

        // Files that aren't on the list, and odd ids, are refused.
        let (status, _) = get(
            router.clone(),
            "/api/papers/20261125-120000-0001/paper.json",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = get(router, "/api/papers/..%2F..%2Fx/dpp.pdf").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn empty_requests_are_rejected_without_calling_a_model() {
        let dir = tempfile::tempdir().unwrap();
        let response = test_router(dir.path())
            .oneshot(
                Request::post("/api/papers")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"request": "   "}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn options_always_include_the_local_model() {
        let dir = tempfile::tempdir().unwrap();
        let (status, body) = get(test_router(dir.path()), "/api/options").await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            value["brains"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["spec"] == brains::LOCAL_DEFAULT)
        );
    }
}
