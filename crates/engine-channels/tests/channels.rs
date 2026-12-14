//! The HTTP API and the Telegram bot, end to end, with a scripted brain.

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path as UrlPath, State},
    http::{Request, StatusCode},
    routing::post,
};
use engine_channels::{
    Notifier, Scheduler, SessionLimits, Sessions, TelegramConfig, TelegramNotifier, http, telegram,
};
use engine_core::{Brain, Message, testing::ScriptedBrain};
use engine_flow::{Kit, Project};
use serde_json::{Value, json};
use tower::ServiceExt;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn project(root: &Path) {
    write(
        root,
        "project.toml",
        "name = \"Test Shop\"\ndescription = \"A test\"\n",
    );
    write(
        root,
        "agents/desk.toml",
        "description = \"Front desk\"\ninstructions = \"Be brief.\"\nagents = [\"advisor\"]\n",
    );
    write(
        root,
        "agents/advisor.toml",
        "description = \"Helps the desk\"\ninstructions = \"Advise.\"\n",
    );
    write(
        root,
        "workflows/check.toml",
        r#"
inputs = [{ name = "message" }]
[[steps]]
id = "ok"
type = "approval"
message = "Approve {{input.message}}?"
[[steps]]
id = "done"
type = "template"
text = "approved: {{input.message}}"
"#,
    );
}

fn sessions(root: &Path, brain: &ScriptedBrain, limits: SessionLimits) -> Arc<Sessions> {
    let brain = brain.clone();
    let kit = Kit::builder(Project::load(root).unwrap())
        .brains(move |_| Ok(Box::new(brain.clone()) as Box<dyn Brain>))
        .build();
    Arc::new(Sessions::new(kit, limits))
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn chat_keeps_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![
        Message::assistant("Hi Riya!"),
        Message::assistant("Rs 500."),
    ]);
    let app = http::router(sessions(dir.path(), &brain, SessionLimits::default()), None);

    let (status, project) = call(&app, "GET", "/api/project", None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(project["name"], "Test Shop");
    assert_eq!(
        project["agents"][0]["name"], "desk",
        "the front door comes before its helper"
    );
    assert_eq!(project["agents"][1]["name"], "advisor");
    assert_eq!(project["workflows"][0]["inputs"][0]["name"], "message");

    let (status, first) = call(
        &app,
        "POST",
        "/api/agents/desk/chat",
        None,
        json!({"message": "I'm Riya"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["reply"], "Hi Riya!");
    let session = first["session_id"].as_str().unwrap();

    let (_, second) = call(
        &app,
        "POST",
        "/api/agents/desk/chat",
        None,
        json!({"message": "price?", "session_id": session}),
    )
    .await;
    assert_eq!(second["reply"], "Rs 500.");
    assert_eq!(second["session_id"], session);
    // The model saw the earlier turn the second time.
    let seen = &brain.requests()[1];
    assert!(seen.iter().any(|m| m.content.contains("I'm Riya")));

    let (status, page) = call(&app, "GET", "/health", None, Value::Null).await;
    assert_eq!((status, page), (StatusCode::OK, json!({"ok": true})));
}

#[tokio::test]
async fn bad_requests_get_clear_errors() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let limits = SessionLimits {
        max_messages_per_window: 1,
        ..SessionLimits::default()
    };
    let brain = ScriptedBrain::new(vec![Message::assistant("one")]);
    let app = http::router(sessions(dir.path(), &brain, limits), None);

    let (status, body) = call(
        &app,
        "POST",
        "/api/agents/ghost/chat",
        None,
        json!({"message": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _) = call(
        &app,
        "POST",
        "/api/agents/desk/chat",
        None,
        json!({"message": "  "}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "POST",
        "/api/agents/desk/chat",
        None,
        json!({"message": "hi", "session_id": "../etc"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, first) = call(
        &app,
        "POST",
        "/api/agents/desk/chat",
        None,
        json!({"message": "hi", "session_id": "s1"}),
    )
    .await;
    assert_eq!(first["reply"], "one");
    let (status, body) = call(
        &app,
        "POST",
        "/api/agents/desk/chat",
        None,
        json!({"message": "again", "session_id": "s1"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let (status, _) = call(&app, "GET", "/api/runs/nope", None, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_token_guards_the_api_but_not_the_page() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let app = http::router(
        sessions(
            dir.path(),
            &ScriptedBrain::default(),
            SessionLimits::default(),
        ),
        Some("s3cret".into()),
    );
    assert_eq!(
        call(&app, "GET", "/api/project", None, Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", "/api/project", Some("wrong"), Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", "/api/project", Some("s3cret"), Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    let page = app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
}

#[tokio::test]
async fn workflows_run_and_get_approved_over_http() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let app = http::router(
        sessions(
            dir.path(),
            &ScriptedBrain::default(),
            SessionLimits::default(),
        ),
        None,
    );

    let (status, body) = call(
        &app,
        "POST",
        "/api/workflows/check/runs",
        None,
        json!({"inputs": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, run) = call(
        &app,
        "POST",
        "/api/workflows/check/runs",
        None,
        json!({"inputs": {"message": "refund"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run["status"]["state"], "waiting_approval");
    assert_eq!(run["status"]["message"], "Approve refund?");
    let id = run["id"].as_str().unwrap();

    let (_, runs) = call(&app, "GET", "/api/runs", None, Value::Null).await;
    assert_eq!(runs[0]["id"], id);

    let (_, done) = call(
        &app,
        "POST",
        &format!("/api/runs/{id}/approve"),
        None,
        json!({"approved": true}),
    )
    .await;
    assert_eq!(done["status"]["state"], "done");
    assert_eq!(done["output"], "approved: refund");
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/runs/{id}/approve"),
        None,
        json!({"approved": true}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn the_server_wont_open_up_without_a_token() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let sessions = sessions(
        dir.path(),
        &ScriptedBrain::default(),
        SessionLimits::default(),
    );
    let err = http::serve(sessions, "0.0.0.0:0".parse().unwrap(), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("set a token"));
}

// --- Telegram, against a fake Telegram server -----------------------------

#[derive(Default)]
struct FakeTelegram {
    calls: Vec<(String, Value)>,
    delivered: bool,
    token_ok: bool,
    updates: Option<Value>,
}

async fn fake_method(
    State(state): State<Arc<Mutex<FakeTelegram>>>,
    UrlPath((bot, method)): UrlPath<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut fake = state.lock().unwrap();
    assert_eq!(bot, "botTEST-TOKEN");
    fake.calls.push((method.clone(), body.clone()));
    match method.as_str() {
        "getMe" if fake.token_ok => Json(json!({"ok": true, "result": {"username": "test_bot"}})),
        "getMe" => Json(json!({"ok": false, "description": "Unauthorized"})),
        "getUpdates" if !fake.delivered && fake.updates.is_some() => {
            fake.delivered = true;
            Json(json!({"ok": true, "result": fake.updates.clone().unwrap()}))
        }
        "getUpdates" if !fake.delivered => {
            fake.delivered = true;
            Json(json!({"ok": true, "result": [
                {"update_id": 10, "message": {"chat": {"id": 111}, "text": "fees?"}},
                {"update_id": 11, "message": {"chat": {"id": -222}, "text": "/reset"}},
                {"update_id": 12, "message": {"chat": {"id": 333}}}
            ]}))
        }
        "getUpdates" => {
            drop(fake);
            std::thread::sleep(Duration::from_millis(20));
            Json(json!({"ok": true, "result": []}))
        }
        _ => Json(json!({"ok": true, "result": true})),
    }
}

async fn start_fake(token_ok: bool) -> (String, Arc<Mutex<FakeTelegram>>) {
    start_fake_with(token_ok, None).await
}

async fn start_fake_with(
    token_ok: bool,
    updates: Option<Value>,
) -> (String, Arc<Mutex<FakeTelegram>>) {
    let state = Arc::new(Mutex::new(FakeTelegram {
        token_ok,
        updates,
        ..FakeTelegram::default()
    }));
    let app = Router::new()
        .route("/{bot}/{method}", post(fake_method))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), state)
}

fn telegram_config(base: String) -> TelegramConfig {
    TelegramConfig {
        api_base: base,
        poll_seconds: 1,
        ..TelegramConfig::new("TEST-TOKEN", "desk")
    }
}

#[tokio::test]
async fn the_bot_answers_each_chat() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![Message::assistant("Fees are Rs 500.")]);
    let sessions = sessions(dir.path(), &brain, SessionLimits::default());
    let (base, fake) = start_fake(true).await;
    let bot = tokio::spawn(telegram::run(sessions.clone(), telegram_config(base)));

    let sent = |fake: &Arc<Mutex<FakeTelegram>>| -> Vec<Value> {
        fake.lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(method, _)| method == "sendMessage")
            .map(|(_, body)| body.clone())
            .collect()
    };
    for _ in 0..200 {
        if sent(&fake).len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    bot.abort();

    let messages = sent(&fake);
    let to = |chat: i64| messages.iter().find(|m| m["chat_id"] == chat).unwrap()["text"].clone();
    assert_eq!(to(111), "Fees are Rs 500.");
    assert_eq!(to(-222), "Okay, starting a fresh conversation.");
    assert!(to(333).as_str().unwrap().contains("only read text"));

    // The next poll asked for updates after the last one seen.
    let calls = fake.lock().unwrap().calls.clone();
    let polls: Vec<&Value> = calls
        .iter()
        .filter(|(m, _)| m == "getUpdates")
        .map(|(_, b)| b)
        .collect();
    assert!(polls.len() >= 2);
    assert_eq!(polls[1]["offset"], 13);
    assert!(
        calls
            .iter()
            .any(|(m, b)| m == "sendChatAction" && b["chat_id"] == 111)
    );
}

#[tokio::test]
async fn a_wrong_bot_token_stops_at_once() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let sessions = sessions(
        dir.path(),
        &ScriptedBrain::default(),
        SessionLimits::default(),
    );
    let (base, _) = start_fake(false).await;
    let err = telegram::run(sessions, telegram_config(base))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Unauthorized"), "{err}");
    assert!(
        !err.to_string().contains("TEST-TOKEN"),
        "the token never shows in errors"
    );
}

fn sent_messages(fake: &Arc<Mutex<FakeTelegram>>) -> Vec<Value> {
    fake.lock()
        .unwrap()
        .calls
        .iter()
        .filter(|(method, _)| method == "sendMessage")
        .map(|(_, body)| body.clone())
        .collect()
}

async fn wait_for_messages(fake: &Arc<Mutex<FakeTelegram>>, count: usize) -> Vec<Value> {
    for _ in 0..200 {
        let sent = sent_messages(fake);
        if sent.len() >= count {
            return sent;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    sent_messages(fake)
}

#[tokio::test]
async fn a_private_bot_only_talks_to_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![Message::assistant("Hi owner!")]);
    let sessions = sessions(dir.path(), &brain, SessionLimits::default());
    let updates = json!([
        {"update_id": 1, "message": {"chat": {"id": 111}, "text": "hello"}},
        {"update_id": 2, "message": {"chat": {"id": 999}, "text": "hello"}},
        {"update_id": 3, "message": {"chat": {"id": 999}, "text": "/id"}}
    ]);
    let (base, fake) = start_fake_with(true, Some(updates)).await;
    let subscribers = dir.path().join("data/telegram_chats.json");
    let config = TelegramConfig {
        allowed_chats: vec![111],
        subscribers_file: Some(subscribers.clone()),
        ..telegram_config(base)
    };
    let bot = tokio::spawn(telegram::run(sessions, config));
    let sent = wait_for_messages(&fake, 3).await;
    bot.abort();

    let to = |chat: i64| -> Vec<String> {
        sent.iter()
            .filter(|m| m["chat_id"] == chat)
            .map(|m| m["text"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(to(111), vec!["Hi owner!"]);
    let stranger = to(999).join("\n");
    assert!(
        stranger.contains("private bot") && stranger.contains("999"),
        "{stranger}"
    );
    assert!(stranger.contains("This chat's id is 999."));
    assert_eq!(
        brain.requests().len(),
        1,
        "the stranger never reached the model"
    );
    let saved: Vec<i64> = serde_json::from_str(&fs::read_to_string(subscribers).unwrap()).unwrap();
    assert_eq!(saved, vec![111], "only allowed chats are remembered");
}

#[tokio::test]
async fn scheduled_messages_reach_the_chat_and_its_history() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    write(
        dir.path(),
        "workflows/daily.toml",
        "[[steps]]\nid = \"say\"\ntype = \"template\"\ntext = \"Today's problem: Coin Change\"\n",
    );
    write(
        dir.path(),
        "schedules/morning.toml",
        "workflow = \"daily\"\nat = \"08:00\"\n",
    );
    // The reply after the scheduled message.
    let brain = ScriptedBrain::new(vec![Message::assistant(
        "Hint: think about smaller amounts first.",
    )]);
    let sessions = sessions(dir.path(), &brain, SessionLimits::default());
    assert!(
        sessions.kit().check().is_empty(),
        "{:?}",
        sessions.kit().check()
    );

    let (base, fake) = start_fake(true).await;
    let config = TelegramConfig {
        allowed_chats: vec![111],
        ..telegram_config(base)
    };
    let notifier = Arc::new(TelegramNotifier::new(sessions.clone(), config).unwrap());
    let scheduler = Scheduler::new(sessions.kit().clone(), notifier.clone());

    let morning = |time: &str| {
        chrono::NaiveDateTime::parse_from_str(&format!("2026-12-14 {time}"), "%Y-%m-%d %H:%M")
            .unwrap()
    };
    assert!(
        scheduler.tick(morning("07:30")).await.is_empty(),
        "too early"
    );
    assert_eq!(scheduler.tick(morning("08:00")).await, vec!["morning"]);
    assert!(
        scheduler.tick(morning("08:01")).await.is_empty(),
        "once a day"
    );
    // A restart (a new scheduler) remembers it already ran today.
    let again = Scheduler::new(sessions.kit().clone(), notifier.clone());
    assert!(again.tick(morning("09:00")).await.is_empty());

    let sent = sent_messages(&fake);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["chat_id"], 111);
    assert_eq!(sent[0]["text"], "Today's problem: Coin Change");

    // The owner replies; the agent sees the scheduled message in its history.
    let reply = sessions
        .chat("desk", Some("tg111"), "hint please")
        .await
        .unwrap();
    assert_eq!(reply.reply, "Hint: think about smaller amounts first.");
    let seen = &brain.requests()[0];
    assert!(
        seen.iter()
            .any(|m| m.content.contains("Today's problem: Coin Change"))
    );
}

#[tokio::test]
async fn without_an_allowlist_messages_go_to_chats_that_used_the_bot() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let sessions = sessions(
        dir.path(),
        &ScriptedBrain::default(),
        SessionLimits::default(),
    );
    let (base, fake) = start_fake(true).await;
    let subscribers = dir.path().join("data/telegram_chats.json");
    let config = TelegramConfig {
        subscribers_file: Some(subscribers.clone()),
        ..telegram_config(base)
    };
    let notifier = TelegramNotifier::new(sessions, config).unwrap();
    notifier.notify("nobody yet").await;
    assert!(sent_messages(&fake).is_empty());
    fs::create_dir_all(subscribers.parent().unwrap()).unwrap();
    fs::write(&subscribers, "[5, 6]").unwrap();
    notifier.notify("hello both").await;
    let chats: Vec<Value> = sent_messages(&fake)
        .iter()
        .map(|m| m["chat_id"].clone())
        .collect();
    assert_eq!(chats, vec![json!(5), json!(6)]);
}

#[tokio::test]
async fn per_user_schedules_give_each_person_their_own_run_and_log() {
    use engine_core::testing::tool_call;

    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    write(
        dir.path(),
        "agents/coach.toml",
        "description = \"Coach\"\ninstructions = \"Coach.\"\ntools = [\"save_record\", \"read_records\"]\nper_user = true\n",
    );
    write(
        dir.path(),
        "workflows/morning.toml",
        r#"
output = "{{steps.say}}"
[[steps]]
id = "log"
type = "tool"
tool = "save_record"
args = { collection = "practice", fields = { slug = "coin-change", status = "assigned" } }
[[steps]]
id = "say"
type = "template"
text = "Today: Coin Change ({{steps.log}})"
"#,
    );
    write(
        dir.path(),
        "schedules/morning.toml",
        "workflow = \"morning\"\nat = \"08:00\"\nper_user = true\n",
    );
    // A chat reply from person 111, saved in their own log.
    let brain = ScriptedBrain::new(vec![
        Message::assistant_with_tools(
            "",
            vec![tool_call(
                "save_record",
                json!({"collection": "practice", "fields": {"slug": "coin-change", "status": "solved"}}),
            )],
        ),
        Message::assistant("Nice work!"),
    ]);
    let sessions = sessions(dir.path(), &brain, SessionLimits::default());
    assert!(
        sessions.kit().check().is_empty(),
        "{:?}",
        sessions.kit().check()
    );

    let (base, fake) = start_fake(true).await;
    let config = TelegramConfig {
        allowed_chats: vec![111, 222],
        ..telegram_config(base)
    };
    let notifier = Arc::new(TelegramNotifier::new(sessions.clone(), config).unwrap());
    let scheduler = Scheduler::new(sessions.kit().clone(), notifier);
    let at = chrono::NaiveDateTime::parse_from_str("2026-12-14 08:00", "%Y-%m-%d %H:%M").unwrap();
    assert_eq!(scheduler.tick(at).await, vec!["morning"]);

    // Each person got their own message, built from their own log.
    let sent = sent_messages(&fake);
    assert_eq!(sent.len(), 2);
    for message in &sent {
        assert_eq!(
            message["text"],
            "Today: Coin Change (Saved to practice (record #1).)"
        );
    }
    let users = dir.path().join("data/users");
    let log =
        |chat: &str| fs::read_to_string(users.join(chat).join("records/practice.jsonl")).unwrap();
    assert_eq!(log("tg111").lines().count(), 1);
    assert_eq!(log("tg222").lines().count(), 1);
    assert!(
        !dir.path().join("data/records/practice.jsonl").exists(),
        "nothing shared"
    );

    // Person 111 reports back in chat: only their log changes.
    let reply = sessions
        .chat("coach", Some("tg111"), "solved it in 30 min")
        .await
        .unwrap();
    assert_eq!(reply.reply, "Nice work!");
    assert_eq!(log("tg111").lines().count(), 2);
    assert_eq!(log("tg222").lines().count(), 1);
}

#[tokio::test]
async fn shared_agents_keep_one_list_for_everyone() {
    use engine_core::testing::tool_call;

    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    write(
        dir.path(),
        "agents/desk.toml",
        "description = \"Front desk\"\ninstructions = \"Be brief.\"\ntools = [\"save_record\"]\n",
    );
    let lead = |name: &str| {
        Message::assistant_with_tools(
            "",
            vec![tool_call(
                "save_record",
                json!({"collection": "leads", "fields": {"name": name}}),
            )],
        )
    };
    let brain = ScriptedBrain::new(vec![
        lead("Riya"),
        Message::assistant("ok"),
        lead("Aman"),
        Message::assistant("ok"),
    ]);
    let sessions = sessions(dir.path(), &brain, SessionLimits::default());
    sessions
        .chat("desk", Some("visitor1"), "I'm Riya")
        .await
        .unwrap();
    sessions
        .chat("desk", Some("visitor2"), "I'm Aman")
        .await
        .unwrap();
    let leads = fs::read_to_string(dir.path().join("data/records/leads.jsonl")).unwrap();
    assert_eq!(
        leads.lines().count(),
        2,
        "both visitors' leads in the one shared list"
    );
}
