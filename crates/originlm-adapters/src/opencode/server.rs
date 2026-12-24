//! Kit-owned `opencode serve` for a discovered OpenCode install.
//!
//! Mirrors how T3 Code drives OpenCode: spawn `opencode serve` on a free
//! loopback port with a per-process `OPENCODE_SERVER_PASSWORD`, talk to it over
//! HTTP basic auth, and kill the whole process tree when the metadata probe or
//! session ends. Only the native binary is executed (never the npm `.cmd`
//! shim), external plugins are disabled with `--pure`, and sessions are
//! created with a deny-all permission ruleset (see `client::open`).
use crate::{
    http::{Authentication, Endpoint},
    process::{LaunchSpec, ManagedChild, capture},
};
use originlm_contracts::*;
use originlm_discovery::ProfileScope;
use originlm_runtime::{Agent, BoxFuture, TurnContext};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    hash::{BuildHasher, Hasher},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const STARTUP: Duration = Duration::from_secs(20);

fn missing() -> DomainError {
    DomainError::new(
        ErrorCode::RuntimeMissing,
        "A native OpenCode executable is unavailable",
    )
}

const NPM_PACKAGES: [&str; 2] = ["opencode-ai", "@opencode/cli"];

/// The native OpenCode binary behind a discovered command. The npm shim
/// (`opencode.cmd` / `opencode.ps1` / extensionless `opencode` on Windows)
/// is resolved to the packaged `opencode.exe` (`opencode-ai` or `@opencode/cli`) rather than run through a shell.
pub fn resolve_executable(candidate: &Path) -> Result<PathBuf> {
    if !candidate.is_absolute() || !candidate.is_file() {
        return Err(missing());
    }
    let name = candidate
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // The desktop app carries the same command line as `opencode-cli`.
    if name == "opencode.exe" || name == "opencode-cli.exe" {
        return Ok(candidate.to_owned());
    }
    let wrapper =
        name == "opencode.cmd" || name == "opencode.ps1" || (cfg!(windows) && name == "opencode");
    if wrapper {
        let base = candidate.parent().ok_or_else(missing)?;
        // OpenCode 1.x ships as `opencode-ai`, 2.x as `@opencode/cli`; both
        // npm prefix layouts (Windows beside the shim, Unix under `../lib`).
        for package in NPM_PACKAGES {
            for root in ["node_modules", "../lib/node_modules"] {
                let binary = base.join(root).join(package).join("bin/opencode.exe");
                if binary.is_file() {
                    return Ok(binary);
                }
            }
        }
        return Err(missing());
    }
    if !cfg!(windows) && (name == "opencode" || name == "opencode-cli") {
        return Ok(candidate.to_owned());
    }
    Err(missing())
}

fn password() -> String {
    // Per-process random keys seeded from OS entropy; 128 bits is plenty for a
    // loopback-only basic-auth secret that lives as long as one server.
    let mut out = String::with_capacity(32);
    for salt in 0u64..2 {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(salt);
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        hasher.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", hasher.finish()));
    }
    out
}

fn free_port() -> Result<u16> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|_| {
            DomainError::new(
                ErrorCode::ProviderUnavailable,
                "No loopback port for OpenCode",
            )
        })
}

pub struct ManagedServer {
    child: ManagedChild,
    pub endpoint: Endpoint,
    /// The `/provider` catalog read that proved the server was ready.
    pub providers: Value,
}

/// Start `opencode serve` in `cwd` and wait until its authenticated
/// `/provider` endpoint answers.
pub async fn start(located_executable: &Path, cwd: &Path) -> Result<ManagedServer> {
    start_scoped(located_executable, cwd, None).await
}

/// Start `opencode serve` with an exact account scope. When `scope` is present,
/// HOME/XDG roots are replaced inside the child instead of inherited from the
/// host process.
pub async fn start_scoped(
    located_executable: &Path,
    cwd: &Path,
    scope: Option<&ProfileScope>,
) -> Result<ManagedServer> {
    let executable = resolve_executable(located_executable)?;
    let environment = scope.map(super::scope_environment).unwrap_or_default();
    // OpenCode 2 uses a different launch and HTTP/event protocol. Do not
    // start it with legacy flags or infer a generation from a 200 HTML page.
    let version = capture(
        LaunchSpec {
            executable: executable.clone(),
            args: vec!["--version".into()],
            cwd: cwd.into(),
            env: environment.clone(),
        },
        Duration::from_secs(4),
    )
    .await?;
    super::version::require_legacy(&version)?;
    run(executable, cwd, environment, Generation::One).await
}

/// Start an OpenCode 2 server for one session. It is not the person's
/// background service: it writes no service descriptor, so nothing else finds
/// it, and it ends when this process does.
pub(super) async fn start_for_session(
    executable: &Path,
    cwd: &Path,
    environment: BTreeMap<OsString, OsString>,
) -> Result<ManagedServer> {
    run(executable.into(), cwd, environment, Generation::Two).await
}

fn ended() -> DomainError {
    DomainError::new(
        ErrorCode::ProviderUnavailable,
        "OpenCode server exited during startup",
    )
}
fn not_ready() -> DomainError {
    DomainError::new(ErrorCode::Timeout, "OpenCode server did not become ready")
}
/// `{"url":"http://127.0.0.1:PORT"}`, printed once the port is OpenCode's.
fn announced_port(line: &str) -> Option<u16> {
    let said: Value = serde_json::from_str(line).ok()?;
    let port = said["url"].as_str()?.strip_prefix("http://127.0.0.1:")?;
    port.trim_end_matches('/').parse().ok().filter(|p| *p != 0)
}

#[derive(Clone, Copy)]
enum Generation {
    One,
    Two,
}

async fn run(
    executable: PathBuf,
    cwd: &Path,
    mut environment: BTreeMap<OsString, OsString>,
    generation: Generation,
) -> Result<ManagedServer> {
    // OpenCode 2 chooses a port itself and says which on its output. An app's
    // secret goes to that server, and a port chosen here could be taken by
    // another program before OpenCode has it.
    let port = match generation {
        Generation::One => free_port()?,
        Generation::Two => 0,
    };
    let secret = password();
    // Never an argument: other programs can read those.
    environment.insert("OPENCODE_SERVER_PASSWORD".into(), secret.clone().into());
    let (flag, catalog) = match generation {
        Generation::One => ("--pure", "provider"),
        // With `--stdio` the server ends when its input closes.
        Generation::Two => ("--stdio", "api/provider"),
    };
    let spec = LaunchSpec {
        executable,
        args: vec![
            "serve".into(),
            flag.into(),
            "--hostname=127.0.0.1".into(),
            format!("--port={port}").into(),
        ],
        cwd: cwd.into(),
        env: environment,
    };
    let mut child = match generation {
        Generation::One => ManagedChild::spawn(spec)?,
        Generation::Two => ManagedChild::spawn_tied(spec)?,
    };
    let deadline = Instant::now() + STARTUP;
    let port = match generation {
        Generation::One => port,
        Generation::Two => {
            let printed = child.printed(announced_port);
            let said = tokio::time::timeout(STARTUP, printed).await;
            match said {
                Ok(Some(port)) => port,
                other => {
                    child.shutdown().await;
                    return Err(if other.is_ok() { ended() } else { not_ready() });
                }
            }
        }
    };
    let endpoint = Endpoint::new(
        &format!("http://127.0.0.1:{port}/"),
        Authentication::Basic("opencode".into(), secret),
        true,
    )?;
    loop {
        if child.exited() {
            return Err(ended());
        }
        if let Ok(Ok(providers)) = tokio::time::timeout(
            Duration::from_secs(5),
            endpoint.json_query_limited(catalog, &[], None, 16 * 1024 * 1024),
        )
        .await
        {
            // The answer counts only while the child that has the port lives.
            if child.exited() {
                return Err(ended());
            }
            return Ok(ManagedServer {
                child,
                endpoint,
                providers,
            });
        }
        if Instant::now() >= deadline {
            child.shutdown().await;
            return Err(not_ready());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

impl ManagedServer {
    pub(super) fn exited(&mut self) -> bool {
        self.child.exited()
    }
    /// Waits until the server has ended by itself.
    pub(super) async fn end(&mut self) {
        while !self.child.exited() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    pub(super) async fn shutdown(&mut self) {
        self.child.shutdown().await;
    }
    /// The outcome of opening a session here: the server ends with the
    /// session, or at once when there is none.
    pub(super) async fn own(mut self, opened: Result<Box<dyn Agent>>) -> Result<Box<dyn Agent>> {
        match opened {
            Ok(inner) => Ok(Box::new(ServerAgent {
                inner,
                child: self.child,
            })),
            Err(error) => {
                self.child.shutdown().await;
                Err(error)
            }
        }
    }
}

/// Live metadata: a short-lived server answers `/provider`, then dies.
/// Live metadata: OpenCode 2 answers from its running local service; OpenCode
/// 1.x gets a short-lived kit-owned server so `/provider` can be read.
pub async fn probe(
    located_executable: &Path,
    connection: &str,
    route: &str,
) -> Result<ConnectionMetadata> {
    probe_scoped(located_executable, None, connection, route).await
}

/// Probe with an exact account scope. A scoped OpenCode request reads and
/// starts only that account's service descriptor; it never falls back to the
/// process-global HOME/XDG service.
pub async fn probe_scoped(
    located_executable: &Path,
    scope: Option<&ProfileScope>,
    connection: &str,
    route: &str,
) -> Result<ConnectionMetadata> {
    let executable = resolve_executable(located_executable)?;
    let cwd = std::env::current_dir().map_err(|_| {
        DomainError::new(
            ErrorCode::ProviderUnavailable,
            "OpenCode working directory is unavailable",
        )
    })?;
    let environment = scope.map(super::scope_environment).unwrap_or_default();
    let version = capture(
        LaunchSpec {
            executable: executable.clone(),
            args: vec!["--version".into()],
            cwd,
            env: environment,
        },
        Duration::from_secs(4),
    )
    .await?;
    if super::version::installed_major(&version) == Some(2) {
        return super::v2_service::probe_with_install(
            &executable,
            scope,
            connection,
            route,
            &version,
        )
        .await;
    }
    let dir = tempfile::Builder::new()
        .prefix("originlm-opencode-probe-")
        .tempdir()
        .map_err(|_| {
            DomainError::new(
                ErrorCode::ProviderUnavailable,
                "Isolated workspace unavailable",
            )
        })?;
    let mut server = start_scoped(&executable, dir.path(), scope).await?;
    let result = super::catalog(connection, route, &server.providers, &BTreeMap::new());
    server.child.shutdown().await;
    result
}

/// A text session on a kit-owned server; closing the session stops the server.
pub async fn open(
    located_executable: &Path,
    model: Model,
    provider: String,
    workspace: PathBuf,
) -> Result<Box<dyn Agent>> {
    open_session(located_executable, model, provider, workspace, false, None).await
}
/// Like [`open`]; `persistent` keeps the native session in OpenCode's storage
/// on suspend, and `resume` reattaches such a session on a new server.
pub async fn open_session(
    located_executable: &Path,
    model: Model,
    provider: String,
    workspace: PathBuf,
    persistent: bool,
    resume: Option<String>,
) -> Result<Box<dyn Agent>> {
    let server = start(located_executable, &workspace).await?;
    let opened = super::client::open_session(
        server.endpoint.clone(),
        model,
        provider,
        workspace,
        persistent,
        resume,
    )
    .await;
    server.own(opened).await
}

struct ServerAgent {
    inner: Box<dyn Agent>,
    child: ManagedChild,
}
impl Agent for ServerAgent {
    fn turn<'a>(
        &'a mut self,
        prompt: String,
        options: BTreeMap<String, Value>,
        context: TurnContext,
    ) -> BoxFuture<'a, ()> {
        self.inner.turn(prompt, options, context)
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let result = self.inner.close().await;
            self.child.shutdown().await;
            result
        })
    }
    fn native_resumption(&self) -> bool {
        self.inner.native_resumption()
    }
    fn image_input(&self) -> bool {
        self.inner.image_input()
    }
    fn suspend(&mut self) -> BoxFuture<'_, String> {
        Box::pin(async move {
            let id = self.inner.suspend().await?;
            self.child.shutdown().await;
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_server_on_this_computer_is_believed() {
        let port = super::announced_port;
        assert_eq!(port("{\"url\":\"http://127.0.0.1:50372\"}\n"), Some(50372));
        for other in [
            "",
            "ready",
            "{\"url\":\"http://127.0.0.1:0\"}",
            "{\"url\":\"http://10.0.0.2:50372\"}",
            "{\"url\":\"http://127.0.0.1:50372@example.com\"}",
        ] {
            assert_eq!(port(other), None, "{other}");
        }
    }
}
