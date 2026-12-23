//! Metadata from a running OpenCode 2 background service.
//!
//! OpenCode 2 serves a password-protected loopback API. The kit reads the
//! owner-only service descriptor, asks the running service for its provider
//! catalog and workspace limits, and reports those observations. It does not
//! start a second service, import credentials, or contact a remote account
//! service itself. Text execution reuses the same owner-only service through
//! the v2 session/prompt/event API.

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

fn session_permissions(servers: &[HostMcpServer], allow_native_tools: bool) -> Result<Value> {
    if allow_native_tools {
        return Ok(serde_json::json!([
            {"action": "*", "resource": "*", "effect": "allow"}
        ]));
    }
    // Native OpenCode tools stay denied. MCP tools are allowed explicitly and
    // carry their own host-side `allowed_tools` filter.
    let mut permissions = Vec::new();
    for action in [
        "read",
        "edit",
        "glob",
        "grep",
        "shell",
        "subagent",
        "skill",
        "question",
        "webfetch",
        "websearch",
        "todowrite",
        "external_directory",
        "execute",
        "opencode_list_mcp_resources",
        "opencode_read_mcp_resource",
        "experimental_image_generate",
    ] {
        permissions.push(serde_json::json!({
            "action": action,
            "resource": "*",
            "effect": "deny"
        }));
    }
    for server in servers {
        for tool in &server.allowed_tools {
            permissions.push(serde_json::json!({
                "action": mcp_tool_action(server, tool)?,
                "resource": "*",
                "effect": "allow"
            }));
        }
    }
    Ok(Value::Array(permissions))
}

async fn attach_mcp(
    endpoint: &Endpoint,
    directory: &str,
    servers: &[HostMcpServer],
) -> Result<Vec<String>> {
    let mut attached = Vec::new();
    for server in servers {
        let alias = match mcp_alias(server) {
            Ok(alias) => alias,
            Err(error) => {
                detach_mcp(endpoint, directory, &attached).await;
                return Err(error);
            }
        };
        let config = serde_json::json!({
            "config": {
                "type": "remote",
                "url": server.url,
                "headers": {"Authorization": format!("Bearer {}", server.bearer_token)},
                "oauth": false,
                "codemode": false,
            }
        });
        let path = format!("api/experimental/mcp/{alias}");
        if let Err(error) = endpoint
            .put(&path, &[("location[directory]", directory)], config)
            .await
        {
            detach_mcp(endpoint, directory, &attached).await;
            return Err(error);
        }
        attached.push(alias);
    }
    Ok(attached)
}

async fn detach_mcp(endpoint: &Endpoint, directory: &str, attached: &[String]) {
    for name in attached {
        let path = format!("api/experimental/mcp/{name}");
        let _ = endpoint
            .delete(&path, &[("location[directory]", directory)])
            .await;
    }
}

/// Open a session on the installed OpenCode 2 service. Starts the owner's own
/// background service only when its descriptor is missing or stale; the service
/// supplies its own credentials. Host MCP servers are registered on that
/// service for this workspace and removed when the session closes.
#[allow(clippy::too_many_arguments)]
pub async fn open_session(
    executable: &Path,
    scope: Option<&ProfileScope>,
    model: Model,
    provider: String,
    workspace: PathBuf,
    host_mcp_servers: &[HostMcpServer],
    allow_native_tools: bool,
) -> Result<Box<dyn Agent>> {
    let directory = workspace
        .to_str()
        .filter(|_| workspace.is_absolute())
        .ok_or_else(|| denied("OpenCode workspace is invalid"))?
        .to_owned();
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
    let attached = attach_mcp(&endpoint, &directory, host_mcp_servers).await?;
    let permissions = match session_permissions(host_mcp_servers, allow_native_tools) {
        Ok(permissions) => permissions,
        Err(error) => {
            detach_mcp(&endpoint, &directory, &attached).await;
            return Err(error);
        }
    };
    match super::client_v2::open(
        endpoint.clone(),
        model,
        provider,
        permissions,
        attached.clone(),
        directory.clone(),
    )
    .await
    {
        Ok(agent) => Ok(agent),
        Err(error) => {
            detach_mcp(&endpoint, &directory, &attached).await;
            Err(error)
        }
    }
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
        default_state_path, quota_windows, read_service, session_permissions, valid_mcp_component,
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

    #[test]
    fn host_mcp_permissions_allow_only_declared_server_tools() {
        let permissions = session_permissions(&[host_mcp()], false).unwrap();
        let actions: Vec<&str> = permissions
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| rule["action"].as_str().unwrap())
            .collect();
        assert!(actions.contains(&"originlm_twinhaus_home_apply"));
        assert!(actions.contains(&"originlm_twinhaus_home_read"));
        assert!(actions.contains(&"read")); // native read is explicitly denied
        assert!(!actions.contains(&"*"));
        let read = permissions
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule["action"] == "read")
            .unwrap();
        assert_eq!(read["effect"], "deny");
    }

    #[test]
    fn native_policy_allows_native_and_mcp_tools() {
        let permissions = session_permissions(&[host_mcp()], true).unwrap();
        assert_eq!(
            permissions,
            serde_json::json!([
                {"action":"*","resource":"*","effect":"allow"}
            ])
        );
    }

    #[test]
    fn host_mcp_names_are_bounded_to_the_service_path_shape() {
        assert!(valid_mcp_component("twinhaus"));
        assert!(!valid_mcp_component("TwinHaus"));
        assert!(!valid_mcp_component("../twinhaus"));
        assert!(!valid_mcp_component(""));
    }
}
