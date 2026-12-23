//! OpenCode 2 metadata fixtures; no installed client or credential is used.
use axum::{Json, Router, extract::State, routing::get};
use originlm_adapters::opencode::{self, OwnTools, v2_service};
use originlm_contracts::{
    AuthState, ConnectionMetadata, ErrorCode, HostMcpServer, Model, Observation,
};
use originlm_discovery::ProfileScope;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone)]
struct Fixture {
    connections: Vec<Value>,
    go_connections: Vec<Value>,
    limits: Value,
    /// How many reads of the model list answer empty before it is loaded.
    cold_reads: Arc<AtomicUsize>,
}

async fn server(connections: Vec<Value>, limits: Value) -> (String, tokio::task::JoinHandle<()>) {
    server_with_go(connections, Vec::new(), limits).await
}

async fn server_with_go(
    connections: Vec<Value>,
    go_connections: Vec<Value>,
    limits: Value,
) -> (String, tokio::task::JoinHandle<()>) {
    cold_server(connections, go_connections, limits, 0).await
}

async fn cold_server(
    connections: Vec<Value>,
    go_connections: Vec<Value>,
    limits: Value,
    cold_reads: usize,
) -> (String, tokio::task::JoinHandle<()>) {
    let state = Fixture {
        connections,
        go_connections,
        limits,
        cold_reads: Arc::new(AtomicUsize::new(cold_reads)),
    };
    let app = Router::new()
        .route(
            "/api/provider",
            get(|State(_): State<Fixture>| async {
                Json(json!({"data":[
                    {"id":"opencode","name":"OpenCode","activation":"enabled"},
                    {"id":"opencode-go","name":"OpenCode Go","activation":"enabled"}
                ]}))
            }),
        )
        .route(
            "/api/model",
            get(|State(s): State<Fixture>| async move {
                if s
                    .cold_reads
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok()
                {
                    return Json(json!({"data":[]}));
                }
                Json(json!({"data":[
                    {"id":"console-model","providerID":"opencode","name":"Console model","enabled":true,"capabilities":{"input":["text"],"output":["text"],"tools":false},"variants":[],"limit":{}}
                ]}))
            }),
        )
        .route(
            "/api/integration/opencode",
            get(|State(s): State<Fixture>| async move {
                Json(json!({"data":{"id":"opencode","name":"OpenCode Console","connections":s.connections}}))
            }),
        )
        .route(
            "/api/integration/opencode-go",
            get(|State(s): State<Fixture>| async move {
                Json(json!({"data":{"id":"opencode-go","name":"OpenCode Go","connections":s.go_connections}}))
            }),
        )
        .route(
            "/api/experimental/usage/limits",
            get(|State(s): State<Fixture>| async move {
                Json(json!({"data":s.limits}))
            }),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

fn scope(root: &std::path::Path) -> ProfileScope {
    ProfileScope {
        config_home: root.join("config"),
        data_home: root.join("data"),
        state_home: root.join("state"),
    }
}

fn write_descriptor(root: &std::path::Path, url: &str) {
    let path = root.join("state/opencode/service.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({
            "id": "fixture",
            "version": "2.2.5",
            "url": url.trim_end_matches('/'),
            "password": "fixture-password-for-tests",
        })
        .to_string(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn console_oauth_connection_is_authenticated_without_workspace_limits() {
    let (url, server) = server(
        vec![json!({"type":"credential","id":"cred","label":"Personal","method":"oauth"})],
        json!({}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    write_descriptor(root.path(), &url);
    let metadata = v2_service::probe_scoped(
        Some(&scope(root.path())),
        "connection",
        "route",
        "opencode v2.2.5",
    )
    .await
    .unwrap();
    assert_eq!(
        metadata.auth.value(),
        Some(&AuthState::Authenticated),
        "console OAuth must not be reported as unconfigured"
    );
    assert!(
        metadata
            .diagnostics
            .iter()
            .any(|code| code == "OPENCODE_2_CONNECTION_REPORTED_NOT_UPSTREAM_VERIFIED")
    );
    assert!(
        metadata
            .models
            .iter()
            .any(|model| model.native_id == "console-model")
    );
    server.abort();
}

#[tokio::test]
async fn workspace_limits_remain_stronger_authentication_evidence() {
    let (url, server) = server(
        Vec::new(),
        json!({"workspace":{"id":"workspace-1"},"go":{"weekly":{"percent":10,"resetsAt":1790000000}}}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    write_descriptor(root.path(), &url);
    let metadata = v2_service::probe_scoped(
        Some(&scope(root.path())),
        "connection",
        "route",
        "opencode v2.2.5",
    )
    .await
    .unwrap();
    assert_eq!(metadata.auth.value(), Some(&AuthState::Authenticated));
    assert!(
        metadata
            .quota_pools
            .iter()
            .any(|pool| !pool.windows.is_empty())
    );
    assert!(
        !metadata
            .diagnostics
            .iter()
            .any(|code| code == "OPENCODE_2_CONNECTION_REPORTED_NOT_UPSTREAM_VERIFIED")
    );
    server.abort();
}

#[tokio::test]
async fn go_key_connection_is_authenticated_without_console_account() {
    let (url, server) = server_with_go(
        Vec::new(),
        vec![json!({"type":"credential","id":"cred","label":"OpenCode Go","method":"key"})],
        json!(null),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    write_descriptor(root.path(), &url);
    let metadata = v2_service::probe_scoped(
        Some(&scope(root.path())),
        "connection",
        "route",
        "opencode v2.5.1",
    )
    .await
    .unwrap();
    assert_eq!(
        metadata.auth.value(),
        Some(&AuthState::Authenticated),
        "an OpenCode Go key must not be reported as needing sign-in"
    );
    server.abort();
}

#[tokio::test]
async fn no_connection_remains_unknown() {
    let (url, server) = server(Vec::new(), json!({})).await;
    let root = tempfile::tempdir().unwrap();
    write_descriptor(root.path(), &url);
    let metadata = v2_service::probe_scoped(
        Some(&scope(root.path())),
        "connection",
        "route",
        "opencode v2.2.5",
    )
    .await
    .unwrap();
    assert!(metadata.auth.value().is_none());
    server.abort();
}

fn app_tools() -> HostMcpServer {
    HostMcpServer {
        name: "fixture".into(),
        url: "http://127.0.0.1:7000/mcp".into(),
        bearer_token: "token".repeat(8),
        allowed_tools: vec!["look".into()],
    }
}

fn model() -> Model {
    Model {
        id: "model".into(),
        route_id: "route".into(),
        native_id: "native".into(),
        name: "Native".into(),
        revision: "r".into(),
        is_default: true,
        capabilities: vec![],
        options: vec![],
        context_window: Observation::unknown("fixture"),
    }
}

/// The person's service with these tool servers in the folder; it keeps every
/// request it receives.
async fn service_with(names: &[&str]) -> (String, Arc<Mutex<Vec<String>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listed: Vec<Value> = names
        .iter()
        .map(|name| json!({"name":name,"status":{"status":"connected"}}))
        .collect();
    let kept = requests.clone();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let (kept, listed) = (kept.clone(), listed.clone());
        async move {
            kept.lock()
                .unwrap()
                .push(format!("{} {}", request.method(), request.uri().path()));
            Json(json!({"data": listed}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, requests)
}

async fn refusal(root: &std::path::Path, native_tools: bool) -> originlm_contracts::DomainError {
    v2_service::open_session(
        &root.join("no-such-opencode"),
        Some(&scope(root)),
        model(),
        "opencode".into(),
        root.to_owned(),
        &[app_tools()],
        native_tools,
    )
    .await
    .err()
    .expect("a session with app tools must be refused")
}

#[tokio::test]
async fn a_session_with_app_tools_is_refused_and_adds_nothing_to_the_persons_service() {
    let dir = tempfile::tempdir().unwrap();
    let (url, requests) = service_with(&["their_own", "originlm_fixture_two"]).await;
    write_descriptor(dir.path(), &url);
    for native_tools in [false, true] {
        let error = refusal(dir.path(), native_tools).await;
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        assert_eq!(
            error.message,
            "OpenCode cannot keep this app's tools to this chat yet"
        );
    }
    // One read each: no tool server added or removed, no session opened.
    assert_eq!(*requests.lock().unwrap(), ["GET /api/mcp", "GET /api/mcp"]);
}

#[tokio::test]
async fn the_refusal_names_what_an_older_helper_left_and_leaves_it_there() {
    let dir = tempfile::tempdir().unwrap();
    let (url, requests) = service_with(&["their_own", "originlm_fixture", "originlm_other"]).await;
    write_descriptor(dir.path(), &url);
    let error = refusal(dir.path(), false).await;
    assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
    assert!(error.message.contains("added originlm_fixture to OpenCode"));
    assert!(
        error
            .message
            .contains("restart the OpenCode background service")
    );
    assert!(!error.message.contains("their_own"));
    assert!(!error.message.contains("originlm_other"));
    assert_eq!(*requests.lock().unwrap(), ["GET /api/mcp"]);
}

#[tokio::test]
async fn what_opencode_cannot_keep_to_is_refused_before_any_request() {
    let dir = tempfile::tempdir().unwrap();
    let (url, requests) = service_with(&[]).await;
    write_descriptor(dir.path(), &url);
    for (own_tools, message) in [
        (
            OwnTools::WorkspaceWrite,
            "OpenCode cannot be limited to changing files in this folder yet",
        ),
        (
            OwnTools::Reviewed,
            "OpenCode cannot ask this app before it uses a tool yet",
        ),
    ] {
        // Refused before the version is read, so for OpenCode 1 and 2 alike;
        // this executable does not exist and would fail with another code.
        let error = opencode::open_session(
            &dir.path().join("no-such-opencode"),
            Some(&scope(dir.path())),
            model(),
            "opencode".into(),
            dir.path().to_owned(),
            false,
            None,
            &[],
            own_tools,
        )
        .await
        .err()
        .expect("the session must be refused");
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        assert_eq!(error.message, message);
    }
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refusal_never_starts_the_persons_service() {
    let dir = tempfile::tempdir().unwrap();
    // No descriptor and no executable: a start would fail with another code.
    let error = refusal(dir.path(), false).await;
    assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
}

async fn probe_cold(cold_reads: usize) -> originlm_contracts::Result<ConnectionMetadata> {
    let (url, server) = cold_server(
        vec![],
        vec![json!({"type":"credential","id":"go","label":"Go","method":"key"})],
        json!({}),
        cold_reads,
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    write_descriptor(root.path(), &url);
    let outcome = v2_service::probe_scoped(
        Some(&scope(root.path())),
        "connection",
        "route",
        "opencode v2.6.4",
    )
    .await;
    server.abort();
    outcome
}

#[tokio::test]
async fn a_cold_service_is_asked_again_until_its_models_are_loaded() {
    assert!(!probe_cold(2).await.unwrap().models.is_empty());
}

#[tokio::test]
async fn a_signed_in_service_without_models_is_a_failed_look_not_an_empty_list() {
    let error = probe_cold(usize::MAX).await.unwrap_err();
    assert!(error.message.contains("has not loaded its models yet"));
}
