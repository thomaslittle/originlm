//! Metadata from a running OpenCode 2 background service.
//!
//! OpenCode 2 serves a password-protected loopback API. The kit reads the
//! owner-only service descriptor, asks the running service for its provider
//! catalog and workspace limits, and reports those observations. It does not
//! start a second service, import credentials, or contact a remote account
//! service itself. Text execution reuses the same owner-only service through
//! the v2 session/prompt/event API.

use super::{
    chat_notes::{self, Note},
    tool_chat::{Origin, ToolChat},
};
use crate::{
    http::{Authentication, Endpoint},
    process::LaunchSpec,
};
use chrono::DateTime;
use originlm_contracts::*;
use originlm_discovery::ProfileScope;
use originlm_runtime::Agent;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_DESCRIPTOR: u64 = 8 * 1024;
/// Starting the owner's own background service is bounded; a healthy service
/// answers immediately and the CLI is idempotent.
const SERVICE_START: Duration = Duration::from_secs(20);
/// How often and how long a session's own server is asked whether it is ready.
const READY_READS: usize = 60;
const READY_PAUSE: Duration = Duration::from_millis(200);

fn unavailable(reason: &str) -> DomainError {
    DomainError::new(ErrorCode::ProviderUnavailable, reason)
}

fn denied(reason: &str) -> DomainError {
    DomainError::new(ErrorCode::LocalAccessDenied, reason)
}

fn state_path(scope: Option<&ProfileScope>) -> Option<PathBuf> {
    if let Some(scope) = scope {
        return Some(scope.state_home.join("opencode/service.json"));
    }
    default_state_path(cfg!(windows), |key| std::env::var_os(key))
}

/// The default-scope descriptor: `$XDG_STATE_HOME/opencode/service.json`,
/// else `~/.local/state/opencode/service.json`. Windows does not set `HOME`
/// outside POSIX shells (Git Bash, MSYS2, WSL interop), and OpenCode resolves
/// `~` to the user profile there, so a host started from Explorer, PowerShell
/// or a service falls back to `USERPROFILE`. Empty variables count as unset.
fn default_state_path(windows: bool, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |key: &str| var(key).filter(|value| !value.is_empty());
    let base = set("XDG_STATE_HOME").map(PathBuf::from).or_else(|| {
        set("HOME")
            .or_else(|| windows.then(|| set("USERPROFILE")).flatten())
            .map(|home| PathBuf::from(home).join(".local/state"))
    })?;
    Some(base.join("opencode/service.json"))
}

fn service(scope: Option<&ProfileScope>) -> Result<(String, String)> {
    let path =
        state_path(scope).ok_or_else(|| unavailable("OpenCode state directory is unavailable"))?;
    read_service(&path)
}

fn read_service(path: &Path) -> Result<(String, String)> {
    let metadata = fs::metadata(path).map_err(|_| {
        unavailable("OpenCode 2 background service is not running; start `opencode` first")
    })?;
    if !metadata.is_file() || metadata.len() > MAX_DESCRIPTOR {
        return Err(unavailable("OpenCode service descriptor is invalid"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(denied("OpenCode service descriptor is not owner-only"));
        }
    }
    let bytes =
        fs::read(path).map_err(|_| unavailable("OpenCode service descriptor is unreadable"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| unavailable("OpenCode service descriptor is malformed"))?;
    let url = value["url"]
        .as_str()
        .filter(|url| {
            (url.starts_with("http://127.0.0.1:") || url.starts_with("http://[::1]:"))
                && !url.contains('@')
                && url.len() <= 128
        })
        .ok_or_else(|| denied("OpenCode service URL is not loopback"))?;
    let password = value["password"]
        .as_str()
        .filter(|password| password.len() >= 16 && password.len() <= 512)
        .ok_or_else(|| denied("OpenCode service credential is invalid"))?;
    if let Some(pid) = value["pid"].as_u64()
        && pid > 0
        && !process_is_alive(pid)
    {
        // A stopped OpenCode service leaves this descriptor behind. Treating
        // its port as authoritative keeps every later probe pinned to a dead
        // endpoint, so usage can never advance.
        return Err(unavailable(
            "OpenCode 2 background service is stopped; its descriptor is stale",
        ));
    }
    Ok((url.trim_end_matches('/').to_string(), password.to_string()))
}

fn process_is_alive(pid: u64) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Other platforms have no portable, dependency-free PID liveness
        // check here; an unreachable endpoint still triggers one recovery.
        let _ = pid;
        true
    }
}

fn service_environment(scope: Option<&ProfileScope>) -> BTreeMap<OsString, OsString> {
    if let Some(scope) = scope {
        return super::scope_environment(scope);
    }
    // Legacy default OpenCode scope: the CLI resolves its own state and
    // credential store from the owner's environment. Pass only those roots;
    // never a server password or a session-specific OPENCODE_CONFIG_CONTENT.
    const KEYS: [&str; 11] = [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
        "TEMP",
        "PATH",
    ];
    KEYS.into_iter()
        .filter_map(|key| std::env::var_os(key).map(|value| (OsString::from(key), value)))
        .collect()
}

/// Ask the installed OpenCode CLI to start its own background service. With an
/// exact scope this is the account's service, never the process-global default.
async fn ensure_service(executable: &Path, scope: Option<&ProfileScope>) -> Result<()> {
    let cwd = std::env::current_dir()
        .map_err(|_| unavailable("OpenCode working directory is unavailable"))?;
    crate::process::start_service(
        LaunchSpec {
            executable: executable.to_owned(),
            args: vec!["service".into(), "start".into()],
            cwd,
            env: service_environment(scope),
        },
        SERVICE_START,
    )
    .await
    .map_err(|_| unavailable("OpenCode 2 background service could not be started"))?;
    Ok(())
}

fn observed<T>(value: T, source: EvidenceSource) -> Observation<T> {
    Observation::Known {
        value,
        source,
        observed_at: Timestamp::now(),
        freshness: Freshness::Fresh,
        verification: Verification::Observed,
        expires_at: None,
    }
}

fn service_evidence(reference: &str) -> EvidenceSource {
    EvidenceSource::new(EvidenceKind::OfficialApi, "opencode", reference)
}

fn decimal(value: f64) -> Result<DecimalString> {
    DecimalString::try_from(value.max(0.0).round().to_string())
        .map_err(|_| DomainError::new(ErrorCode::InvalidRequest, "OpenCode usage value is invalid"))
}

fn quota_windows(
    connection: &str,
    route: &str,
    go_route: Option<&str>,
    limits: &Value,
) -> Result<Vec<QuotaPool>> {
    let Some(go) = limits["data"]["go"].as_object() else {
        return Ok(Vec::new());
    };
    let pool_id = stable_id("pool", &[connection, "opencode-go"]);
    let mut windows = Vec::new();
    for (key, label, duration) in [
        ("rolling", "Rolling", None),
        ("weekly", "Weekly", Some(604_800)),
        ("monthly", "Monthly", None),
    ] {
        let Some(entry) = go.get(key) else { continue };
        let Some(percent) = entry["percent"].as_f64() else {
            continue;
        };
        let used = decimal(percent)?;
        let remaining = decimal(100.0 - percent)?;
        let reading = UsageReading {
            unit: "percent".into(),
            used: used.clone(),
            limit: Some(decimal(100.0)?),
            remaining: Some(remaining),
            used_fraction: Some((percent / 100.0).clamp(0.0, 1.0)),
        };
        let resets_at = entry["resetsAt"]
            .as_i64()
            .map(|millis| {
                if millis > 1_000_000_000_000 {
                    millis / 1000
                } else {
                    millis
                }
            })
            .and_then(|secs| DateTime::from_timestamp(secs, 0))
            .and_then(|stamp| {
                Timestamp::try_from(stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).ok()
            });
        windows.push(UsageWindow {
            id: stable_id("window", &[&pool_id, key]),
            label: label.into(),
            reading: observed(reading, service_evidence("OpenCode workspace usage limits")),
            resets_at,
            duration_seconds: duration,
        });
    }
    if windows.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![QuotaPool {
        id: pool_id,
        account_id: None,
        connection_ids: vec![connection.into()],
        // Attribute Go usage to the exact `opencode-go` route when the catalog
        // exposes it; a plain `opencode`/Zen route must never inherit it.
        route_ids: vec![go_route.unwrap_or(route).into()],
        sharing: "account".into(),
        windows,
    }])
}

/// Probe the running service through its owner-only descriptor. Callers that
/// have the installed executable should use [`probe_with_install`] so a stale
/// descriptor left by a stopped service can recover instead of pinning usage
/// to a dead endpoint forever.
pub async fn probe(connection: &str, route: &str, version: &str) -> Result<ConnectionMetadata> {
    probe_scoped(None, connection, route, version).await
}

/// Probe an exact account scope. The service descriptor and any recovery start
/// are confined to the supplied config/data/state roots.
pub async fn probe_scoped(
    scope: Option<&ProfileScope>,
    connection: &str,
    route: &str,
    version: &str,
) -> Result<ConnectionMetadata> {
    let (url, password) = service(scope)?;
    probe_endpoint(&url, &password, connection, route, version).await
}

fn valid_mcp_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn mcp_alias(server: &HostMcpServer) -> Result<String> {
    if !valid_mcp_component(&server.name) {
        return Err(DomainError::new(
            ErrorCode::InvalidRequest,
            "Host MCP server name is invalid",
        ));
    }
    Ok(format!("originlm_{}", server.name))
}

fn mcp_tool_action(server: &HostMcpServer, tool: &str) -> Result<String> {
    if !valid_mcp_component(tool) {
        return Err(DomainError::new(
            ErrorCode::InvalidRequest,
            "Host MCP tool name is invalid",
        ));
    }
    Ok(format!("{}_{}", mcp_alias(server)?, tool))
}

/// The tool rules of one session. OpenCode applies the last rule that matches,
/// so everything is forbidden first and only the app's own listed tools are
/// allowed after it: a tool that a later OpenCode adds stays forbidden without
/// a change here. With the native-tools grant everything is allowed except the
/// tools of apps, which an older helper may have left on the person's service.
fn session_permissions(servers: &[HostMcpServer], allow_native_tools: bool) -> Result<Value> {
    let rule = |action: &str, effect: &str| serde_json::json!({"action": action, "resource": "*", "effect": effect});
    let mut permissions = if allow_native_tools {
        vec![rule("*", "allow"), rule("originlm_*", "deny")]
    } else {
        vec![rule("*", "deny")]
    };
    if !servers.is_empty() {
        // With these a chat makes others act: it can prompt another app's chat,
        // or make a session that this app's list of tools does not bind.
        permissions.push(rule("opencode_session_*", "deny"));
        permissions.push(rule("automation_*", "deny"));
    }
    for server in servers {
        for tool in &server.allowed_tools {
            permissions.push(rule(&mcp_tool_action(server, tool)?, "allow"));
        }
    }
    Ok(Value::Array(permissions))
}

/// The tools of `servers`: the name OpenCode gives each, and the name reported
/// to the app.
fn app_tools(servers: &[HostMcpServer]) -> Result<BTreeMap<String, String>> {
    let mut names = BTreeMap::new();
    for server in servers {
        for tool in &server.allowed_tools {
            let reported = format!("mcp__{}__{tool}", server.name);
            // `a` + `b_c` and `a_b` + `c` are one name to OpenCode.
            if names
                .insert(mcp_tool_action(server, tool)?, reported)
                .is_some()
            {
                return Err(DomainError::new(
                    ErrorCode::InvalidRequest,
                    "Two host MCP tools have the same name in OpenCode",
                ));
            }
        }
    }
    Ok(names)
}

/// Add the app's tool servers to a server that only this session uses, and
/// wait until OpenCode has reached each of them.
pub(super) async fn attach_mcp(
    endpoint: &Endpoint,
    directory: &str,
    servers: &[HostMcpServer],
) -> Result<()> {
    let here = [("location[directory]", directory)];
    let mut waiting = Vec::new();
    for server in servers {
        let alias = mcp_alias(server)?;
        let config = serde_json::json!({
            "config": {
                "type": "remote",
                "url": server.url,
                "headers": {"Authorization": format!("Bearer {}", server.bearer_token)},
                "oauth": false,
                "codemode": false,
            }
        });
        endpoint
            .put(&format!("api/experimental/mcp/{alias}"), &here, config)
            .await?;
        waiting.push(alias);
    }
    for _ in 0..READY_READS {
        let listed = endpoint.json_query("api/mcp", &here, None).await?;
        let status = |alias: &str| {
            listed["data"]
                .as_array()
                .and_then(|all| all.iter().find(|entry| entry["name"] == alias))
                .and_then(|entry| entry["status"]["status"].as_str())
        };
        waiting.retain(|alias| status(alias) != Some("connected"));
        if waiting.is_empty() {
            return Ok(());
        }
        if waiting
            .iter()
            .any(|alias| !matches!(status(alias), None | Some("pending")))
        {
            break;
        }
        tokio::time::sleep(READY_PAUSE).await;
    }
    Err(unavailable("OpenCode could not reach this app's tools"))
}

/// A server that has just started answers before it has loaded its models.
pub(super) async fn wait_for_model(
    endpoint: &Endpoint,
    provider: &str,
    model: &Model,
) -> Result<()> {
    for _ in 0..READY_READS {
        let models = read_models(endpoint).await?;
        if models["data"].as_array().is_some_and(|all| {
            all.iter().any(|entry| {
                entry["providerID"] == provider && entry["id"] == model.native_id.as_str()
            })
        }) {
            return Ok(());
        }
        tokio::time::sleep(READY_PAUSE).await;
    }
    Err(unavailable(
        "OpenCode does not offer the selected model in this chat",
    ))
}

/// Configuration for a server of our own, on top of the person's: do not start
/// the tool servers they set up, which this chat may not use. A rule for
/// `mcp.use` in the person's own configuration comes after this one and wins.
const ONLY_APP_TOOL_SERVERS: &str = r#"{"policies":[{"action":"mcp.use","resource":"*","effect":"deny"},{"action":"mcp.use","resource":"originlm_*","effect":"allow"}]}"#;

/// How long the server of a chat stays without a message.
const IDLE: Duration = Duration::from_secs(5 * 60);

/// How the chats with an app's tools are kept.
#[doc(hidden)]
pub struct ToolChats {
    pub idle: Duration,
    /// Where OriginLM notes the chats it makes; `None` notes nothing.
    pub notes: Option<PathBuf>,
}
impl Default for ToolChats {
    fn default() -> Self {
        Self {
            idle: IDLE,
            notes: None,
        }
    }
}

/// OpenCode 2 offers a tool server to every session in the same folder of one
/// server process, those of other apps and of the person included. So a session
/// with an app's tools gets a server of its own. It uses the person's OpenCode
/// folders, because only there does OpenCode find their sign-in, and the
/// chat is therefore in their list, named after the app.
#[allow(clippy::too_many_arguments)]
async fn open_on_own_server(
    executable: &Path,
    scope: Option<&ProfileScope>,
    model: Model,
    provider: String,
    directory: String,
    servers: &[HostMcpServer],
    allow_native_tools: bool,
    chats: ToolChats,
) -> Result<Box<dyn Agent>> {
    let permissions = session_permissions(servers, allow_native_tools)?;
    let app_tools = app_tools(servers)?;
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    let title = format!("{}: OriginLM chat", names.join(", "));
    let mut environment = service_environment(scope);
    if !allow_native_tools {
        environment.insert(
            "OPENCODE_CONFIG_CONTENT".into(),
            ONLY_APP_TOOL_SERVERS.into(),
        );
    }
    let origin = Origin {
        executable: executable.into(),
        environment,
        directory: directory.clone(),
        provider: provider.clone(),
        model: model.clone(),
        servers: servers.to_vec(),
    };
    let mut server = origin.start().await?;
    let opened = super::client_v2::open_with_tools(
        server.endpoint.clone(),
        model,
        provider,
        permissions,
        directory,
        &title,
        app_tools,
    )
    .await;
    match opened {
        // With OpenCode's own tools an agent or a program may still be at work
        // there after the answer, so that server stays.
        Ok(client) => {
            let note = chats.notes.as_deref().and_then(|directory| {
                let place = chat_notes::place(&origin.environment);
                Note::create(directory, place, client.session()?)
            });
            if let Some(directory) = chats.notes {
                let place = chat_notes::place(&origin.environment);
                let endpoint = server.endpoint.clone();
                tokio::spawn(async move {
                    chat_notes::remove_left(&directory, &place, &endpoint).await;
                });
            }
            let idle = (!allow_native_tools).then_some(chats.idle);
            Ok(Box::new(ToolChat::new(origin, client, server, idle, note)))
        }
        Err(error) => {
            server.shutdown().await;
            Err(error)
        }
    }
}

/// Open a session on the installed OpenCode 2 service. Starts the owner's own
/// background service only when its descriptor is missing or stale; the service
/// supplies its own credentials. Nothing is ever added to that service: a
/// session with app tools gets a server of its own.
pub async fn open_session(
    executable: &Path,
    scope: Option<&ProfileScope>,
    model: Model,
    provider: String,
    workspace: PathBuf,
    host_mcp_servers: &[HostMcpServer],
    allow_native_tools: bool,
) -> Result<Box<dyn Agent>> {
    open_session_with(
        executable,
        scope,
        model,
        provider,
        workspace,
        host_mcp_servers,
        allow_native_tools,
        ToolChats::default(),
    )
    .await
}

/// [`open_session`], with a say in how a chat with app tools is kept.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn open_session_with(
    executable: &Path,
    scope: Option<&ProfileScope>,
    model: Model,
    provider: String,
    workspace: PathBuf,
    host_mcp_servers: &[HostMcpServer],
    allow_native_tools: bool,
    chats: ToolChats,
) -> Result<Box<dyn Agent>> {
    let directory = workspace
        .to_str()
        .filter(|_| workspace.is_absolute())
        .ok_or_else(|| denied("OpenCode workspace is invalid"))?
        .to_owned();
    if !host_mcp_servers.is_empty() {
        return open_on_own_server(
            executable,
            scope,
            model,
            provider,
            directory,
            host_mcp_servers,
            allow_native_tools,
            chats,
        )
        .await;
    }
    let permissions = session_permissions(&[], allow_native_tools)?;
    let (url, password) = match service(scope) {
        Ok(value) => value,
        Err(_) => {
            ensure_service(executable, scope).await?;
            service(scope)?
        }
    };
    let endpoint = Endpoint::new(
        &format!("{url}/"),
        Authentication::Basic("opencode".into(), password),
        true,
    )?;
    super::client_v2::open(endpoint, model, provider, permissions, directory).await
}

/// Probe the installed OpenCode 2 service, starting the owner's own background
/// service when the descriptor is missing or points at a stopped process. The
/// service supplies its own credentials; none are read or replaced here.
pub async fn probe_with_install(
    executable: &Path,
    scope: Option<&ProfileScope>,
    connection: &str,
    route: &str,
    version: &str,
) -> Result<ConnectionMetadata> {
    let (url, password, started) = match service(scope) {
        Ok((url, password)) => (url, password, false),
        Err(_) => {
            ensure_service(executable, scope).await?;
            let (url, password) = service(scope)?;
            (url, password, true)
        }
    };
    match probe_endpoint(&url, &password, connection, route, version).await {
        Ok(metadata) => Ok(metadata),
        Err(error)
            if !started
                && matches!(
                    error.code,
                    ErrorCode::ProviderUnavailable
                        | ErrorCode::ProtocolIncompatible
                        | ErrorCode::Timeout
                ) =>
        {
            // A descriptor can outlive its service (for example after the
            // OpenCode app or CLI stops), or its old port can be reused.
            // Recover once through the installed CLI, then use its fresh
            // descriptor. This starts the owner's service, never a second one.
            ensure_service(executable, scope).await?;
            let (url, password) = service(scope)?;
            probe_endpoint(&url, &password, connection, route, version).await
        }
        Err(error) => Err(error),
    }
}

const MODEL_LOAD_READS: usize = 10;
const MODEL_LOAD_PAUSE: Duration = Duration::from_millis(500);

async fn read_models(endpoint: &Endpoint) -> Result<Value> {
    endpoint
        .json_query_limited("api/model", &[], None, 16 * 1024 * 1024)
        .await
        .map_err(|_| unavailable("OpenCode 2 model inventory is unavailable"))
}

async fn probe_endpoint(
    url: &str,
    password: &str,
    connection: &str,
    route: &str,
    version: &str,
) -> Result<ConnectionMetadata> {
    let endpoint = Endpoint::new(
        &format!("{url}/"),
        Authentication::Basic("opencode".into(), password.to_string()),
        true,
    )?;
    let mut models = read_models(&endpoint).await?;
    // A service that has just started answers before it has loaded its
    // catalogs, so an empty list is asked again for a few seconds.
    for _ in 0..MODEL_LOAD_READS {
        if models["data"]
            .as_array()
            .is_none_or(|list| !list.is_empty())
        {
            break;
        }
        tokio::time::sleep(MODEL_LOAD_PAUSE).await;
        models = read_models(&endpoint).await?;
    }
    let providers = endpoint
        .json_query_limited("api/provider", &[], None, 4 * 1024 * 1024)
        .await
        .map_err(|_| unavailable("OpenCode 2 provider inventory is unavailable"))?;
    // The Console account (`opencode`) and an OpenCode Go key
    // (`opencode-go`) are separate integrations; either one is a saved
    // OpenCode sign-in.
    let mut integrations = Vec::new();
    for path in ["api/integration/opencode", "api/integration/opencode-go"] {
        if let Ok(value) = endpoint
            .json_query_limited(path, &[], None, 1024 * 1024)
            .await
        {
            integrations.push(value);
        }
    }
    let limits = endpoint
        .json_query_limited("api/experimental/usage/limits", &[], None, 1024 * 1024)
        .await
        .ok();

    let mut metadata =
        super::catalog_v2::catalog(connection, route, &providers, &models, &BTreeMap::new())?;
    metadata.version = observed(
        version
            .trim()
            .trim_start_matches("opencode ")
            .trim_start_matches('v')
            .to_string(),
        service_evidence("OpenCode CLI --version"),
    );
    metadata.auth = match limits.as_ref() {
        Some(limits) if limits["data"]["workspace"]["id"].as_str().is_some() => observed(
            AuthState::Authenticated,
            service_evidence("Authenticated workspace limits returned by the local service"),
        ),
        _ => match integrations
            .iter()
            .filter_map(|value| value["data"]["connections"].as_array())
            .find(|connections| !connections.is_empty())
        {
            // OpenCode's own integration endpoints list the saved account.
            // Console OAuth accounts often expose no workspace limits, but the
            // native client still reports the connection; treating that as
            // unconfigured hid a working console login. This is native-reported
            // authentication, not an independent upstream request.
            Some(_) => observed(
                AuthState::Authenticated,
                service_evidence("OpenCode integration connection list"),
            ),
            None => Observation::unknown("OPENCODE_NO_CONNECTION"),
        },
    };
    if models["data"].as_array().is_some_and(Vec::is_empty)
        && metadata.auth.value() == Some(&AuthState::Authenticated)
    {
        return Err(unavailable(
            "OpenCode has not loaded its models yet; ask again in a moment",
        ));
    }
    if let Some(limits) = limits.as_ref() {
        let go_route = metadata
            .additional_routes
            .iter()
            .find(|route| route.provider_id == "opencode-go")
            .map(|route| route.id.clone());
        metadata.quota_pools = quota_windows(connection, route, go_route.as_deref(), limits)?;
    }
    metadata.diagnostics = vec!["OPENCODE_2_METADATA_FROM_LOCAL_SERVICE".into()];
    if metadata.auth.value() == Some(&AuthState::Authenticated)
        && limits
            .as_ref()
            .is_none_or(|limits| limits["data"]["workspace"]["id"].as_str().is_none())
    {
        metadata
            .diagnostics
            .push("OPENCODE_2_CONNECTION_REPORTED_NOT_UPSTREAM_VERIFIED".into());
    }
    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::{
        app_tools, default_state_path, quota_windows, read_service, session_permissions,
        valid_mcp_component,
    };
    use originlm_contracts::HostMcpServer;
    use std::ffi::OsString;
    use std::io::Write;
    use std::path::PathBuf;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, OsString)> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), OsString::from(value)))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn default_descriptor_prefers_xdg_then_home() {
        let both = env(&[("XDG_STATE_HOME", "/xdg"), ("HOME", "/home/u")]);
        assert_eq!(
            default_state_path(false, both),
            Some(PathBuf::from("/xdg").join("opencode/service.json"))
        );
        let home = env(&[("HOME", "/home/u"), ("USERPROFILE", "/profile")]);
        assert_eq!(
            default_state_path(true, home),
            Some(PathBuf::from("/home/u/.local/state").join("opencode/service.json"))
        );
    }

    #[test]
    fn windows_without_home_uses_the_user_profile() {
        let profile = env(&[("HOME", ""), ("USERPROFILE", r"C:\Users\someone")]);
        assert_eq!(
            default_state_path(true, &profile),
            Some(
                PathBuf::from(r"C:\Users\someone")
                    .join(".local/state")
                    .join("opencode/service.json")
            )
        );
        // Elsewhere USERPROFILE means nothing; no root is guessed.
        assert_eq!(default_state_path(false, &profile), None);
        assert_eq!(default_state_path(true, env(&[])), None);
    }

    #[test]
    fn rejects_non_loopback_and_insecure_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        let mut file = std::fs::File::create(&path).unwrap();
        write!(
            file,
            "{}",
            serde_json::json!({"url":"http://10.0.0.1:9000","password":"0123456789abcdef0123456789abcdef"})
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(read_service(&path).is_err());
    }

    #[test]
    fn accepts_a_loopback_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        let mut file = std::fs::File::create(&path).unwrap();
        write!(
            file,
            "{}",
            serde_json::json!({"url":"http://127.0.0.1:49374","password":"0123456789abcdef0123456789abcdef"})
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let (url, password) = read_service(&path).unwrap();
        assert_eq!(url, "http://127.0.0.1:49374");
        assert_eq!(password.len(), 32);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_a_descriptor_whose_service_pid_is_dead() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        let mut file = std::fs::File::create(&path).unwrap();
        write!(
            file,
            "{}",
            serde_json::json!({"url":"http://127.0.0.1:49374","pid":4294967295u64,"password":"0123456789abcdef0123456789abcdef"})
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let error = read_service(&path).unwrap_err();
        assert_eq!(
            error.code,
            originlm_contracts::ErrorCode::ProviderUnavailable
        );
    }

    #[test]
    fn go_pool_uses_the_exact_go_route_and_never_zen() {
        let limits = serde_json::json!({"data":{"go":{
            "rolling":{"percent":14,"resetsAt":1793272155000u64},
            "weekly":{"percent":23,"resetsAt":1793577600000u64},
            "monthly":{"percent":61,"resetsAt":1795241023000u64}
        }}});
        let pools = quota_windows("connection", "route-zen", Some("route-go"), &limits).unwrap();
        assert_eq!(pools[0].route_ids, vec!["route-go".to_string()]);
        assert_eq!(
            pools[0].id,
            originlm_contracts::stable_id("pool", &["connection", "opencode-go"])
        );
        // Without a published Go route the catalog falls back to the root
        // route; the deterministic pool id still proves it is the Go pool.
        let pools = quota_windows("connection", "route-zen", None, &limits).unwrap();
        assert_eq!(pools[0].route_ids, vec!["route-zen".to_string()]);
    }

    fn host_mcp() -> HostMcpServer {
        HostMcpServer {
            name: "twinhaus".into(),
            url: "http://127.0.0.1:7000/mcp".into(),
            bearer_token: "token".repeat(8),
            allowed_tools: vec!["home_apply".into(), "home_read".into()],
        }
    }

    /// OpenCode's own rule: the last rule that matches decides.
    fn allowed(permissions: &serde_json::Value, tool: &str) -> bool {
        permissions
            .as_array()
            .unwrap()
            .iter()
            .rfind(|rule| {
                assert_eq!(rule["resource"], "*");
                let action = rule["action"].as_str().unwrap();
                action
                    .strip_suffix('*')
                    .map_or(action == tool, |start| tool.starts_with(start))
            })
            .is_some_and(|rule| rule["effect"] == "allow")
    }

    #[test]
    fn a_tool_nobody_knows_yet_is_forbidden() {
        let text_only = session_permissions(&[], false).unwrap();
        let with_app = session_permissions(&[host_mcp()], false).unwrap();
        for tool in [
            "a_tool_invented_by_a_later_opencode",
            // Offered by OpenCode 2.6.4 while tools were forbidden by name.
            "opencode_session_create",
            "automation_create",
            "generate_image",
            "read",
            "shell",
            // Another app's tool, and one this app did not list.
            "originlm_other_home_read",
            "originlm_twinhaus_home_delete",
        ] {
            assert!(!allowed(&text_only, tool), "text only: {tool}");
            assert!(!allowed(&with_app, tool), "with app tools: {tool}");
        }
        assert!(!allowed(&text_only, "originlm_twinhaus_home_read"));
        assert!(allowed(&with_app, "originlm_twinhaus_home_read"));
        assert!(allowed(&with_app, "originlm_twinhaus_home_apply"));
    }

    #[test]
    fn native_tools_do_not_include_the_tools_of_apps() {
        let native = session_permissions(&[], true).unwrap();
        assert!(allowed(&native, "shell"));
        assert!(!allowed(&native, "originlm_twinhaus_home_read"));
    }

    #[test]
    fn a_chat_with_app_tools_cannot_act_through_another_session() {
        let own = session_permissions(&[host_mcp()], true).unwrap();
        for tool in [
            "opencode_session_prompt",
            "opencode_session_create",
            "automation_create",
        ] {
            assert!(!allowed(&own, tool), "{tool}");
        }
        assert!(allowed(&own, "shell"));
    }

    #[test]
    fn two_tools_that_opencode_would_mix_up_are_refused() {
        let server = |name: &str, tool: &str| HostMcpServer {
            name: name.into(),
            allowed_tools: vec![tool.into()],
            ..host_mcp()
        };
        let names = app_tools(&[server("one", "look"), server("two", "look")]).unwrap();
        assert_eq!(names["originlm_one_look"], "mcp__one__look");
        assert!(app_tools(&[server("a", "b_c"), server("a_b", "c")]).is_err());
    }

    #[test]
    fn host_mcp_names_are_bounded_to_the_service_path_shape() {
        assert!(valid_mcp_component("twinhaus"));
        assert!(!valid_mcp_component("TwinHaus"));
        assert!(!valid_mcp_component("../twinhaus"));
        assert!(!valid_mcp_component(""));
    }
}
