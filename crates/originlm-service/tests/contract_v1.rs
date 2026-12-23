//! OriginLM's side of contract v1, clause by clause: docs/contract/v1-tests.md.
//!
//! Fixture agents and a temporary home only: no network, no sign-in. A test that
//! cannot pass yet is not skipped. It runs, and docs/contract/not-yet.md names
//! the exact point where it must stop.
#[path = "../../originlm-core/tests/common/mod.rs"]
mod common;
use originlm_contracts::*;
use originlm_core::ClientPolicy;
use originlm_discovery::{HostPlatform, LocatedClient, ScanEnvironment, ScanResult, Scanner};
use originlm_platform::NativeFilesystem;
use originlm_runtime::{Agent, BoxFuture, TurnContext, prelude_agent};
use originlm_service::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

// ---- The "not yet" list

/// A broken promise: the short name of the point, and what was seen there.
type Broken = (&'static str, String);
/// Sessions opened: the model, and the native conversation gone on with.
type Opened = Arc<Mutex<Vec<(String, Option<String>)>>>;
type Outcome = std::result::Result<(), Broken>;

macro_rules! must {
    ($holds:expr, $point:literal, $($seen:tt)+) => {
        if !$holds {
            return Err(($point, format!($($seen)+)));
        }
    };
}

fn not_yet() -> BTreeMap<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/contract/not-yet.md");
    let text = std::fs::read_to_string(path).unwrap();
    let written = text.split("## Not written yet").next().unwrap();
    written
        .lines()
        .filter_map(|line| {
            let mut cells = line.strip_prefix("| `")?.split('|');
            let test = cells.next()?.trim().trim_matches('`');
            let point = cells.next()?.trim().trim_matches('`');
            Some((test.to_owned(), point.to_owned()))
        })
        .collect()
}

fn settle(test: &str, outcome: Outcome) {
    match (not_yet().get(test), outcome) {
        (None, Ok(())) => {}
        (None, Err((point, seen))) => panic!("{test} stopped at {point}: {seen}"),
        (Some(_), Ok(())) => panic!("{test} passes: take it off docs/contract/not-yet.md"),
        (Some(expected), Err((point, seen))) => {
            assert_eq!(expected, point, "{test} stopped somewhere else: {seen}");
            eprintln!("NOT YET {test}: {point}: {seen}");
        }
    }
}

#[test]
fn the_not_yet_list_names_only_tests_of_this_file() {
    let known = ["01", "03", "04", "05", "08", "10", "11"].map(|n| format!("contract_v1_{n}"));
    let listed = not_yet();
    assert!(listed.keys().all(|test| known.contains(test)), "{listed:?}");
}

// ---- The common start

/// What reached the provider.
#[derive(Clone, Debug)]
struct Received {
    model: String,
    prompt: String,
    options: BTreeMap<String, Value>,
}

#[derive(Clone, Default)]
struct Fixture {
    inventory: Arc<Mutex<Option<Snapshot>>>,
    received: Arc<Mutex<Vec<Received>>>,
    /// Model, native session it was asked to continue.
    opened: Opened,
}

struct Provider {
    model: String,
    fixture: Fixture,
}
impl Agent for Provider {
    fn turn<'a>(
        &'a mut self,
        prompt: String,
        options: BTreeMap<String, Value>,
        mut cx: TurnContext,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.fixture.received.lock().unwrap().push(Received {
                model: self.model.clone(),
                prompt: prompt.clone(),
                options,
            });
            let words = prompt.lines().last().unwrap_or_default();
            // "use input_tokens=5 ..." reports exactly these counts.
            if let Some(counts) = words.strip_prefix("use ") {
                for (unit, used) in counts.split(' ').filter_map(|part| part.split_once('=')) {
                    cx.emit(EventPayload::Usage {
                        unit: unit.into(),
                        used: used.into(),
                    })?;
                }
            }
            cx.emit(EventPayload::TextDelta {
                text: format!("{} answers", self.model),
            })?;
            if words == "hold" {
                cx.cancelled().await;
                return Err(DomainError::new(ErrorCode::Cancelled, "stopped"));
            }
            Ok(())
        })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// `alpha` is a plan, `beta` a metered route. `effort` is the values offered now.
fn inventory(effort: &[&str], revision: &str) -> Snapshot {
    let mut snapshot = common::fixture();
    snapshot.models.clear();
    let evidence = EvidenceSource::new(EvidenceKind::Synthetic, "synthetic", "contract v1");
    for (name, route) in [
        ("alpha-large", "route-personal"),
        ("alpha-small", "route-personal"),
        ("alpha-broken", "route-personal"),
        ("beta-tiny", "route-work"),
        ("beta-free", "route-work"),
    ] {
        let large = name == "alpha-large";
        snapshot.models.push(Model {
            id: name.into(),
            route_id: route.into(),
            native_id: name.into(),
            name: name.into(),
            revision: if large { revision } else { "1" }.into(),
            is_default: false,
            capabilities: vec![Capability {
                id: "generation.text".into(),
                support: Support::Supported,
                origin: CapabilityOrigin::Model,
                evidence: Observation::reported("reported".into(), evidence.clone()),
                conditions: vec![],
            }],
            options: if large {
                vec![OptionDescriptor {
                    id: "effort".into(),
                    label: "Effort".into(),
                    scope: OptionScope::Session,
                    revision: revision.into(),
                    control: OptionControl::Select {
                        choices: effort
                            .iter()
                            .map(|value| Choice {
                                value: (*value).into(),
                                label: (*value).into(),
                                disabled_reason: None,
                            })
                            .collect(),
                        default_value: None,
                    },
                    current_value: None,
                    category: None,
                    source: None,
                    billing_sensitive: false,
                    permission_sensitive: false,
                }]
            } else {
                vec![]
            },
            context_window: Observation::unknown("NOT_REPORTED"),
        });
    }
    let work = snapshot
        .routes
        .iter_mut()
        .find(|route| route.id == "route-work")
        .unwrap();
    work.billing = Observation::reported(BillingMode::ApiMetered, evidence);
    snapshot
}

fn allow(service: &NativeService) {
    service
        .register_execution(
            "app",
            ExecutionGrant {
                connection_ids: BTreeSet::from(["personal".into(), "work".into()]),
                workspaces: BTreeMap::from([("scratch".into(), std::env::temp_dir())]),
                allow_paid: true,
                ..Default::default()
            },
        )
        .unwrap();
}

async fn start(prices: &Path) -> (NativeService, Fixture) {
    let fixture = Fixture::default();
    *fixture.inventory.lock().unwrap() = Some(inventory(&["low", "high"], "1"));
    let scan = fixture.inventory.clone();
    let seen = fixture.clone();
    let service = NativeService::new(
        Arc::new(move |_| {
            let snapshot = scan.lock().unwrap().clone().unwrap();
            let locations = snapshot
                .connections
                .iter()
                .map(|connection| {
                    let located = LocatedClient {
                        executable_identity: None,
                        provider_id: "test".into(),
                        profile_home: std::env::temp_dir(),
                        executable: None,
                        scope: None,
                    };
                    (connection.id.clone(), located)
                })
                .collect();
            Ok(ScanResult {
                snapshot,
                locations,
                metadata_probes: 0,
            })
        }),
        Duration::ZERO,
    )
    .with_cost_prices(prices.to_path_buf())
    .with_execution(
        BTreeSet::from(["test".into()]),
        Arc::new(move |input| {
            let fixture = seen.clone();
            Box::pin(async move {
                let model = input.model.id.clone();
                let opened = (model.clone(), input.native_resume.clone());
                fixture.opened.lock().unwrap().push(opened);
                if model == "alpha-broken" {
                    return Err(DomainError::new(
                        ErrorCode::ProviderUnavailable,
                        "the fixture does not open",
                    ));
                }
                let agent: Box<dyn Agent> = Box::new(Provider { model, fixture });
                Ok(match input.prior_history {
                    Some(prior) => prelude_agent(agent, prior),
                    None => agent,
                })
            })
        }),
    );
    let mut policy = ClientPolicy::passive();
    policy.admin = true;
    service.register_client("app", policy).unwrap();
    allow(&service);
    ask(&service, "discovery.refresh", json!({})).await.unwrap();
    (service, fixture)
}

async fn ask(service: &NativeService, method: &str, params: Value) -> Result<Value> {
    service.handle("app", method, params).await
}

fn selection(model: &str, revision: &str, options: Value) -> Value {
    let route = if model.starts_with("alpha") {
        "route-personal"
    } else {
        "route-work"
    };
    json!({"routeId":route,"modelId":model,"revision":revision,"options":options})
}

async fn create(service: &NativeService, selection: Value, conversation: &str) -> Value {
    ask(
        service,
        "sessions.create",
        json!({"selection":selection,"workspaceId":"scratch","conversationId":conversation,"allowPaid":true}),
    )
    .await
    .unwrap()
}

async fn change(service: &NativeService, session: &Value, selection: Value) -> Result<Value> {
    ask(
        service,
        "sessions.switchModel",
        json!({"sessionId":session["id"],"selection":selection}),
    )
    .await
}

async fn send(
    service: &NativeService,
    session: &Value,
    prompt: &str,
    request: &str,
) -> Result<Value> {
    ask(
        service,
        "turns.start",
        json!({"sessionId":session["id"],"prompt":prompt,"requestId":request}),
    )
    .await
}

async fn until(service: &NativeService, session: &Value, state: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let now = ask(service, "sessions.get", json!({"sessionId":session["id"]}))
                .await
                .unwrap();
            if now["state"] == state {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the turn never became {state}"));
}

/// Sends one message and waits for its end; returns the turn's id.
async fn turn(service: &NativeService, session: &Value, prompt: &str, request: &str) -> String {
    let started = send(service, session, prompt, request).await.unwrap();
    until(service, session, "completed").await;
    started["turnId"].as_str().unwrap().to_owned()
}

fn last(fixture: &Fixture) -> Received {
    fixture.received.lock().unwrap().last().unwrap().clone()
}

// ---- A provider's program on disk, for 01 and 03

struct Disk {
    home: tempfile::TempDir,
    search: Arc<Mutex<Vec<std::path::PathBuf>>>,
}
impl Disk {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        Self {
            home,
            search: Default::default(),
        }
    }
    fn put(&self, folder: &str, content: &[u8]) {
        let folder = self.home.path().join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("claude");
        std::fs::write(&program, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut search = self.search.lock().unwrap();
        if !search.contains(&folder) {
            search.push(folder);
        }
    }
    fn remove(&self, folder: &str) {
        std::fs::remove_file(self.home.path().join(folder).join("claude")).unwrap();
    }
    fn service(&self) -> NativeService {
        let home = self.home.path().to_path_buf();
        let search = self.search.clone();
        let service = NativeService::new(
            Arc::new(move |cancel| {
                let mut env = ScanEnvironment::for_home(home.clone(), HostPlatform::Linux);
                env.search_path = search.lock().unwrap().clone();
                Scanner::new(NativeFilesystem).scan_selected(&env, &["claude_code"], cancel, |_| {})
            }),
            Duration::ZERO,
        );
        service
            .register_client("app", ClientPolicy::passive())
            .unwrap();
        service
    }
}

/// Route ids and names after a new look.
async fn routes(service: &NativeService) -> BTreeMap<String, String> {
    ask(service, "discovery.refresh", json!({})).await.unwrap();
    let snapshot = ask(service, "snapshot.get", json!({})).await.unwrap();
    snapshot["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| {
            (
                route["id"].as_str().unwrap().to_owned(),
                route["displayName"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

// ---- 01 A provider's program is gone, and still named

async fn program_gone() -> Outcome {
    let disk = Disk::new();
    disk.put("bin", b"version one");
    let service = disk.service();
    let before = routes(&service).await;
    assert_eq!(before.len(), 1, "the fixture needs one route: {before:?}");
    disk.remove("bin");
    let gone = routes(&service).await;
    must!(
        before.iter().all(|(id, name)| gone.get(id) == Some(name)),
        "route_gone",
        "before {before:?}, after {gone:?}"
    );
    disk.put("bin", b"version one");
    let back = routes(&service).await;
    must!(back == before, "route_not_back", "{back:?}");
    Ok(())
}
#[tokio::test]
async fn contract_v1_01() {
    settle("contract_v1_01", program_gone().await);
}

// ---- 03 The same route after a restart and a move

async fn same_route() -> Outcome {
    let disk = Disk::new();
    disk.put("bin", b"version one");
    let before = routes(&disk.service()).await;
    assert_eq!(before.len(), 1, "the fixture needs one route: {before:?}");
    let restarted = routes(&disk.service()).await;
    must!(restarted == before, "restart_changed_id", "{restarted:?}");
    disk.remove("bin");
    disk.put("other/bin", b"version two, longer");
    let moved = routes(&disk.service()).await;
    must!(
        moved.keys().eq(before.keys()),
        "route_id_changed",
        "before {before:?}, after {moved:?}"
    );
    disk.put("bin", b"a second copy");
    let twice = routes(&disk.service()).await;
    must!(twice.len() == 1, "two_copies_two_routes", "{twice:?}");
    Ok(())
}
#[tokio::test]
async fn contract_v1_03() {
    settle("contract_v1_03", same_route().await);
}

// ---- 04 There and back, and nothing old comes to life

async fn there_and_back() -> Outcome {
    let prices = tempfile::tempdir().unwrap();
    let (service, fixture) = start(prices.path()).await;
    let old = selection("alpha-large", "1", json!({"effort":"high"}));
    let first = create(&service, old.clone(), "back").await;
    turn(&service, &first, "one", "1").await;
    let sent = last(&fixture);
    must!(
        sent.options == BTreeMap::from([("effort".into(), json!("high"))]),
        "option_not_sent",
        "{sent:?}"
    );

    let second = change(&service, &first, selection("beta-tiny", "1", json!({})))
        .await
        .unwrap();
    turn(&service, &second, "two", "2").await;
    let sent = last(&fixture);
    must!(
        sent.model == "beta-tiny" && sent.options.is_empty(),
        "old_option_reached_other_model",
        "{sent:?}"
    );

    *fixture.inventory.lock().unwrap() = Some(inventory(&["low"], "2"));
    ask(&service, "discovery.refresh", json!({})).await.unwrap();
    let third = change(&service, &second, selection("alpha-large", "2", json!({})))
        .await
        .unwrap();
    turn(&service, &third, "three", "3").await;
    let sent = last(&fixture);
    must!(
        sent.model == "alpha-large" && sent.options.is_empty(),
        "old_option_came_back",
        "{sent:?}"
    );
    let opened = fixture.opened.lock().unwrap().clone();
    must!(
        opened.len() == 3 && opened.iter().all(|(_, resumed)| resumed.is_none()),
        "old_session_came_back",
        "{opened:?}"
    );
    must!(
        third["id"] != first["id"],
        "old_session_came_back",
        "{third}"
    );

    let stale = change(&service, &third, old).await;
    must!(
        stale
            .as_ref()
            .is_err_and(|error| error.code == ErrorCode::SelectionStale),
        "old_choice_accepted",
        "{stale:?}"
    );
    turn(&service, &third, "four", "4").await;
    let sent = last(&fixture);
    must!(
        sent.model == "alpha-large" && sent.options.is_empty(),
        "refusal_changed_the_choice",
        "{sent:?}"
    );
    Ok(())
}
#[tokio::test]
async fn contract_v1_04() {
    settle("contract_v1_04", there_and_back().await);
}

// ---- 05 No price is not zero

async fn no_price() -> Outcome {
    let prices = tempfile::tempdir().unwrap();
    let (service, _) = start(prices.path()).await;
    let price = |model: &str, input: &str, output: &str| {
        json!({"providerId":"test","nativeModelId":model,"inputUsdPerMillion":input,
               "outputUsdPerMillion":output,"reviewedAt":"2026-12-23","source":"fixture"})
    };
    ask(
        &service,
        "costs.setPrices",
        json!({"prices":[price("alpha-large","3","15"),price("beta-tiny","3","15")]}),
    )
    .await
    .unwrap();
    let record = async |model: &str, prompt: &str| {
        let session = create(
            &service,
            selection(model, "1", json!({})),
            prompt.split(' ').next().unwrap(),
        )
        .await;
        let turn = turn(&service, &session, prompt, "1").await;
        let report = ask(&service, "costs.read", json!({})).await.unwrap();
        report["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["usage"]["turnId"] == turn.as_str())
            .cloned()
            .unwrap_or(Value::Null)
    };
    let plain = "use input_tokens=1000 output_tokens=100";
    for model in ["alpha-small", "beta-free"] {
        let seen = record(model, plain).await;
        must!(
            seen["amountUsd"].is_null() && seen["basis"] == "unknown",
            "missing_price_became_a_number",
            "{model}: {seen}"
        );
    }
    let seen = record("beta-tiny", "says nothing about use").await;
    must!(
        seen["amountUsd"].is_null()
            && seen["usage"]["inputTokens"].is_null()
            && seen["usage"]["outputTokens"].is_null(),
        "missing_use_became_a_number",
        "{seen}"
    );
    let seen = record("beta-tiny", plain).await;
    must!(
        seen["amountUsd"] == "0.0045",
        "plain_estimate_wrong",
        "{seen}"
    );
    // Without a price for cached tokens there is no estimate at all.
    let seen = record(
        "beta-tiny",
        "use input_tokens=1000 cached_input_tokens=900 output_tokens=100",
    )
    .await;
    must!(
        seen["amountUsd"].is_null(),
        "cached_tokens_ignored",
        "{seen}"
    );
    let seen = record("alpha-large", plain).await;
    must!(seen["amountUsd"].is_null(), "dollars_on_a_plan", "{seen}");
    Ok(())
}
#[tokio::test]
async fn contract_v1_05() {
    settle("contract_v1_05", no_price().await);
}

// ---- 08 Another model in the middle

async fn in_the_middle() -> Outcome {
    let prices = tempfile::tempdir().unwrap();
    let (service, fixture) = start(prices.path()).await;
    let first = create(&service, selection("alpha-large", "1", json!({})), "middle").await;
    turn(&service, &first, "My word is heron.", "1").await;
    turn(&service, &first, "And my number is nine.", "2").await;
    let second = change(&service, &first, selection("beta-tiny", "1", json!({})))
        .await
        .unwrap();
    must!(
        second["conversationId"] == "middle" && second["history"]["turns"] == 2,
        "conversation_not_carried",
        "{second}"
    );
    turn(&service, &second, "What was my word?", "3").await;
    let prompt = last(&fixture).prompt;
    let places: Vec<_> = [
        "My word is heron.",
        "And my number is nine.",
        "What was my word?",
    ]
    .iter()
    .map(|words| (prompt.matches(words).count(), prompt.find(words)))
    .collect();
    must!(
        places.iter().all(|(count, _)| *count == 1)
            && places.windows(2).all(|pair| pair[0].1 < pair[1].1)
            && prompt.matches("alpha-large answers").count() == 2,
        "conversation_not_whole",
        "{prompt}"
    );

    send(&service, &second, "hold", "4").await.unwrap();
    let busy = change(&service, &second, selection("alpha-small", "1", json!({}))).await;
    must!(
        busy.as_ref()
            .is_err_and(|error| error.code == ErrorCode::Conflict),
        "changed_under_a_running_turn",
        "{busy:?}"
    );
    let running = ask(&service, "sessions.get", json!({"sessionId":second["id"]}))
        .await
        .unwrap();
    must!(
        running["state"] == "running" && running["selection"]["modelId"] == "beta-tiny",
        "refusal_disturbed_the_turn",
        "{running}"
    );

    let other = create(&service, selection("alpha-large", "1", json!({})), "other").await;
    turn(&service, &other, "Keep this.", "1").await;
    let failed = change(&service, &other, selection("alpha-broken", "1", json!({}))).await;
    must!(failed.is_err(), "broken_model_opened", "{failed:?}");
    turn(&service, &other, "Still here?", "2").await;
    let sent = last(&fixture);
    must!(
        sent.model == "alpha-large" && sent.prompt == "Still here?",
        "failed_change_lost_the_old_session",
        "{sent:?}"
    );
    Ok(())
}
#[tokio::test]
async fn contract_v1_08() {
    settle("contract_v1_08", in_the_middle().await);
}

// ---- 10 A message during a turn: OriginLM's part

async fn no_turn_lost() -> Outcome {
    let prices = tempfile::tempdir().unwrap();
    let (service, fixture) = start(prices.path()).await;
    let session = create(&service, selection("alpha-large", "1", json!({})), "queue").await;
    turn(&service, &session, "first", "same").await;
    let twice = send(&service, &session, "first", "same").await;
    must!(twice.is_err(), "sent_twice", "{twice:?}");
    let held = send(&service, &session, "hold", "2").await.unwrap();
    let busy = send(&service, &session, "too early", "3").await;
    must!(busy.is_err(), "second_turn_began", "{busy:?}");
    ask(&service, "turns.cancel", json!({"turnId":held["turnId"]}))
        .await
        .unwrap();
    until(&service, &session, "cancelled").await;
    let received: Vec<_> = fixture
        .received
        .lock()
        .unwrap()
        .iter()
        .map(|received| received.prompt.clone())
        .collect();
    must!(
        received == ["first", "hold"],
        "wrong_messages_arrived",
        "{received:?}"
    );
    let events = ask(&service, "events.read", json!({})).await.unwrap();
    let ends: Vec<_> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["turnId"] == held["turnId"] && event["payload"]["type"] == "final")
        .collect();
    must!(ends.len() == 1, "not_exactly_one_end", "{ends:?}");
    must!(
        events.to_string().contains("alpha-large answers"),
        "stop_lost_what_was_done",
        "{events}"
    );
    let (twice, busy) = (twice.unwrap_err(), busy.unwrap_err());
    must!(
        twice.code != busy.code || twice.message != busy.message,
        "busy_and_sent_look_alike",
        "{twice:?}"
    );
    Ok(())
}
#[tokio::test]
async fn contract_v1_10() {
    settle("contract_v1_10", no_turn_lost().await);
}

// ---- 11 Consent turned off: OriginLM's part

async fn consent_off() -> Outcome {
    let prices = tempfile::tempdir().unwrap();
    let (service, fixture) = start(prices.path()).await;
    let session = create(&service, selection("alpha-large", "1", json!({})), "kept").await;
    turn(&service, &session, "Remember the heron.", "1").await;
    ask(&service, "grants.revoke", json!({})).await.unwrap();
    let before = fixture.received.lock().unwrap().len();
    let refused = send(&service, &session, "Next", "2").await;
    must!(refused.is_err(), "ran_without_consent", "{refused:?}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    must!(
        fixture.received.lock().unwrap().len() == before,
        "reached_the_provider",
        "{:?}",
        last(&fixture)
    );
    let refused = refused.unwrap_err();
    must!(
        refused.message.contains("personal") && refused.message.contains("turns"),
        "refusal_names_nothing",
        "{refused:?}"
    );
    allow(&service);
    let again = create(&service, selection("alpha-large", "1", json!({})), "kept").await;
    turn(&service, &again, "What was it?", "3").await;
    let prompt = last(&fixture).prompt;
    must!(
        prompt.contains("Remember the heron."),
        "conversation_deleted",
        "{prompt}"
    );
    Ok(())
}
#[tokio::test]
async fn contract_v1_11() {
    settle("contract_v1_11", consent_off().await);
}
