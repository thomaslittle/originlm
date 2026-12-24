//! OpenCode gateway integration; only allowlisted metadata crosses the adapter boundary.
pub mod catalog_v2;
mod chat_notes;
pub mod client;
pub mod client_v2;
mod region;
pub mod server;
mod tool_chat;
pub mod v2_service;
mod version;
use crate::process::{LaunchSpec, capture};
use originlm_contracts::*;
use originlm_discovery::ProfileScope;
use originlm_runtime::Agent;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

/// The folder in which OpenCode reads the person's settings. It is the given one,
/// or `opencode` in it when only that has settings: then the given one is a
/// general configuration folder such as `~/.config`.
fn settings_folder(config_home: &Path) -> PathBuf {
    let has_settings = |folder: &Path| {
        ["opencode.json", "opencode.jsonc", "config.json"]
            .iter()
            .any(|name| folder.join(name).is_file())
    };
    let inner = config_home.join("opencode");
    if has_settings(&inner) && !has_settings(config_home) {
        inner
    } else {
        config_home.to_owned()
    }
}

/// Environment for an exact OpenCode account. Global account roots are never
/// inherited; only executable/temp lookup variables come from the process.
pub(crate) fn scope_environment(scope: &ProfileScope) -> BTreeMap<OsString, OsString> {
    let mut environment = BTreeMap::new();
    let settings = settings_folder(&scope.config_home);
    for (key, value) in [
        ("HOME", &scope.config_home),
        ("USERPROFILE", &scope.config_home),
        ("OPENCODE_CONFIG_DIR", &settings),
        ("XDG_CONFIG_HOME", &scope.config_home),
        ("XDG_DATA_HOME", &scope.data_home),
        ("XDG_STATE_HOME", &scope.state_home),
    ] {
        environment.insert(OsString::from(key), value.as_os_str().to_owned());
    }
    // Keep any Windows app-data fallback inside the scoped config root.
    environment.insert(
        OsString::from("APPDATA"),
        scope.config_home.join("AppData/Roaming").into_os_string(),
    );
    environment.insert(
        OsString::from("LOCALAPPDATA"),
        scope.config_home.join("AppData/Local").into_os_string(),
    );
    for key in [
        "PATH",
        "Path",
        "SystemRoot",
        "SYSTEMROOT",
        "WINDIR",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = std::env::var_os(key) {
            environment.insert(OsString::from(key), value);
        }
    }
    environment
}
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolIncompatible,
        "OpenCode metadata is invalid",
    )
}

/// What a session may do with OpenCode's own tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnTools {
    Forbidden,
    /// Change files in the workspace and nothing else. OpenCode cannot be held
    /// to that yet, so such a session is refused and not given everything.
    WorkspaceWrite,
    /// `reviewRequests`: the app decides about each request. OpenCode's
    /// requests do not reach the app yet, so such a session is refused, in
    /// every permission mode.
    Reviewed,
    /// The separately granted `native_policy`: every tool OpenCode has.
    Everything,
}

/// Open a session on the installed OpenCode client. 2.x uses the
/// owner's local service API; 1.x keeps the kit-owned legacy server.
/// `state_dir` is OriginLM's own; it notes there which chats it made in
/// OpenCode, to remove those that a crash leaves.
#[allow(clippy::too_many_arguments)]
pub async fn open_session(
    executable: &Path,
    scope: Option<&ProfileScope>,
    model: Model,
    provider: String,
    workspace: PathBuf,
    persistent: bool,
    resume: Option<String>,
    host_mcp_servers: &[HostMcpServer],
    own_tools: OwnTools,
    state_dir: Option<&Path>,
) -> Result<Box<dyn Agent>> {
    let refused = |message: &str| Err(DomainError::new(ErrorCode::CapabilityUnsupported, message));
    let allow_native_tools = match own_tools {
        OwnTools::Forbidden => false,
        OwnTools::Everything => true,
        OwnTools::WorkspaceWrite => {
            return refused("OpenCode cannot be limited to changing files in this folder yet");
        }
        OwnTools::Reviewed => {
            return refused("OpenCode cannot ask this app before it uses a tool yet");
        }
    };
    // The discovered command can be an npm/PowerShell shim. Execution must use
    // the native binary for the version probe and the session transport; the
    // bounded process layer refuses wrappers by design.
    let executable = server::resolve_executable(executable)?;
    let cwd = std::env::current_dir().map_err(|_| invalid())?;
    let version = capture(
        LaunchSpec {
            executable: executable.clone(),
            args: vec!["--version".into()],
            cwd,
            env: scope.map(scope_environment).unwrap_or_default(),
        },
        Duration::from_secs(4),
    )
    .await?;
    if version::installed_major(&version) == Some(2) {
        if persistent || resume.is_some() {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnsupported,
                "OpenCode 2 text sessions do not support native resumption",
            ));
        }
        return v2_service::open_session_with(
            &executable,
            scope,
            model,
            provider,
            workspace,
            host_mcp_servers,
            allow_native_tools,
            v2_service::ToolChats {
                notes: state_dir.map(|dir| dir.join("opencode-chats")),
                ..Default::default()
            },
        )
        .await;
    }
    if !host_mcp_servers.is_empty() || allow_native_tools {
        return Err(DomainError::new(
            ErrorCode::CapabilityUnsupported,
            "OpenCode 1.x host tools require the OpenCode 2 local service",
        ));
    }
    server::open_session(&executable, model, provider, workspace, persistent, resume).await
}
fn text(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(invalid)
}
fn evidence() -> EvidenceSource {
    EvidenceSource::new(
        EvidenceKind::OfficialProtocol,
        "opencode",
        "OpenCode /provider catalog",
    )
}

/// OpenCode's Go product is a subscription gateway on the same `opencode`
/// connection, published under the exact provider id `opencode-go`. Token
/// prices in its catalog measure allowance consumption; they do not make it a
/// pay-as-you-go API. Classify only the exact official id: `opencode` (Console
/// PAYG) and lookalikes must stay unknown until billing is declared.
///
/// This is route classification, not entitlement verification: auth, quota,
/// and the Console Extra usage toggle remain separately unknown. It therefore
/// never fabricates an included-quota or zero-overage claim.
pub(crate) fn inferred_gateway_billing(provider_id: &str) -> Option<Observation<BillingMode>> {
    (provider_id == "opencode-go").then(|| Observation::Known {
        value: BillingMode::Subscription,
        source: EvidenceSource::new(
            EvidenceKind::Derived,
            "opencode",
            "OpenCode Go provider id; subscription route class per official OpenCode docs; entitlement, quota and extra usage are not verified",
        ),
        observed_at: Timestamp::now(),
        freshness: Freshness::Fresh,
        verification: Verification::Inferred,
        expires_at: None,
    })
}
fn capability(id: &str, v: &Value) -> Capability {
    let support = match v.as_bool() {
        Some(true) => Support::Supported,
        Some(false) => Support::Unsupported,
        None => Support::Unknown,
    };
    Capability {
        id: id.into(),
        support,
        evidence: if v.is_boolean() {
            Observation::reported("Native gateway capability".into(), evidence())
        } else {
            Observation::unknown("NOT_REPORTED")
        },
        origin: CapabilityOrigin::Model,
        conditions: vec![],
    }
}
pub fn catalog(
    connection: &str,
    root_route: &str,
    raw: &Value,
    billing: &BTreeMap<String, BillingMode>,
) -> Result<ConnectionMetadata> {
    let connected = raw["connected"]
        .as_array()
        .filter(|v| v.len() <= 512)
        .ok_or_else(invalid)?;
    let all = raw["all"]
        .as_array()
        .filter(|v| v.len() <= 512)
        .ok_or_else(invalid)?;
    let gateway_auth = if connected.is_empty() {
        Observation::unknown("OPENCODE_NO_CONNECTED_PROVIDERS")
    } else {
        Observation::reported(
            AuthState::Authenticated,
            EvidenceSource::new(
                EvidenceKind::OfficialProtocol,
                "opencode",
                "OpenCode /provider connected list",
            ),
        )
    };
    let mut result = ConnectionMetadata {
        connection_id: connection.into(),
        route_id: root_route.into(),
        version: Observation::unknown("NOT_REPORTED"),
        auth: gateway_auth,
        plan: Observation::unknown("PLAN_NOT_REPORTED"),
        billing: Observation::unknown("GATEWAY_BILLING_IS_ROUTE_SPECIFIC"),
        account: None,
        models: vec![],
        additional_routes: vec![],
        providers: vec![],
        quota_pools: vec![],
        included_usage_allowed: Observation::unknown("GATEWAY_QUOTA_NOT_REPORTED"),
        diagnostics: vec![
            "GATEWAY_PLAN_AND_USAGE_UNAVAILABLE".into(),
            "UPSTREAM_ACCESS_NOT_INDEPENDENTLY_VALIDATED".into(),
        ],
    };
    let mut seen = BTreeSet::new();
    for provider in all {
        let id = text(&provider["id"])?;
        if !seen.insert(id.clone()) {
            return Err(invalid());
        }
        if !connected.iter().any(|v| v.as_str() == Some(&id)) {
            continue;
        }
        let name = text(&provider["name"])?;
        result.providers.push(Provider {
            id: id.clone(),
            name: name.clone(),
            kind: "gateway_upstream".into(),
        });
        let route_id = stable_id("route", &[root_route, &id]);
        let entries = provider["models"]
            .as_object()
            .filter(|m| m.len() <= 4096)
            .ok_or_else(invalid)?;
        let mut native_seen = BTreeSet::new();
        for item in entries.values() {
            if result.models.len() >= 4096 {
                return Err(invalid());
            }
            let native = text(&item["id"])?;
            if !native_seen.insert(native.clone()) || item["providerID"] != id {
                return Err(invalid());
            }
            let name = text(&item["name"])?;
            let mut options = vec![];
            if let Some(variants) = item["variants"].as_object() {
                if variants.len() > 128 {
                    return Err(invalid());
                }
                let choices = variants
                    .iter()
                    .filter(|(_, v)| v["disabled"] != true)
                    .map(|(key, _)| {
                        Ok(Choice {
                            value: text(&Value::String(key.clone()))?,
                            label: key.clone(),
                            disabled_reason: None,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                if !choices.is_empty() {
                    options.push(OptionDescriptor {
                        id: "variant".into(),
                        label: "Native variant".into(),
                        scope: OptionScope::Turn,
                        revision: "pending".into(),
                        control: OptionControl::Select {
                            choices,
                            default_value: None,
                        },
                        current_value: None,
                        category: Some("reasoning".into()),
                        source: Some(evidence()),
                        billing_sensitive: false,
                        permission_sensitive: false,
                    });
                }
            }
            let capabilities = vec![
                capability("generation.text", &item["capabilities"]["output"]["text"]),
                capability("input.image", &item["capabilities"]["input"]["image"]),
                capability("tools.call", &item["capabilities"]["toolcall"]),
            ];
            let context = item["limit"]["context"]
                .as_u64()
                .map(|n| Observation::reported(n.to_string(), evidence()))
                .unwrap_or_else(|| Observation::unknown("NOT_REPORTED"));
            // Hash only the public semantic descriptor, never gateway keys/headers/private options.
            let revision = stable_id(
                "catalog",
                &[
                    &route_id,
                    &native,
                    &serde_json::to_string(&(
                        &item["capabilities"],
                        &item["limit"],
                        crate::option_signature(&options),
                    ))
                    .map_err(|_| invalid())?,
                ],
            );
            for option in &mut options {
                option.revision = revision.clone();
            }
            result.models.push(Model {
                id: route_model_key(&route_id, &native),
                route_id: route_id.clone(),
                native_id: native.clone(),
                name,
                revision,
                is_default: raw["default"][&id] == native,
                capabilities,
                options,
                context_window: context,
            });
        }
        let revision = stable_id(
            "catalog",
            &[
                &route_id,
                &result
                    .models
                    .iter()
                    .filter(|m| m.route_id == route_id)
                    .map(|m| m.revision.as_str())
                    .collect::<Vec<_>>()
                    .join("|"),
            ],
        );
        result.additional_routes.push(AccessRoute {
            id: route_id,
            connection_id: connection.into(),
            provider_id: id.clone(),
            display_name: format!("OpenCode / {name}"),
            billing: inferred_gateway_billing(&id)
                .or_else(|| {
                    billing
                        .get(&id)
                        .filter(|b| **b != BillingMode::Unknown)
                        .map(|b| {
                            Observation::reported(
                                b.clone(),
                                EvidenceSource::new(
                                    EvidenceKind::UserSupplied,
                                    "opencode",
                                    "Explicit providerBilling declaration; not an inferred subscription",
                                ),
                            )
                        })
                })
                .unwrap_or_else(|| Observation::unknown("UPSTREAM_BILLING_NOT_REPORTED")),
            capabilities: vec![],
            catalog_revision: revision,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn the_settings_are_found_in_either_folder() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().to_owned();
        let inner = home.join("opencode");
        let scope = ProfileScope {
            config_home: home.clone(),
            data_home: home.join("data"),
            state_home: home.join("state"),
        };
        let chosen = || {
            let environment = scope_environment(&scope);
            assert_eq!(environment[&OsString::from("XDG_CONFIG_HOME")], home);
            PathBuf::from(&environment[&OsString::from("OPENCODE_CONFIG_DIR")])
        };
        // No settings yet: never the folder of the whole computer's account.
        assert_eq!(chosen(), home);
        std::fs::create_dir(&inner).unwrap();
        assert_eq!(chosen(), home);
        std::fs::write(inner.join("opencode.jsonc"), "{}").unwrap();
        assert_eq!(chosen(), inner);
        // The exact folder, as documented, wins.
        std::fs::write(home.join("opencode.json"), "{}").unwrap();
        assert_eq!(chosen(), home);
    }
}
