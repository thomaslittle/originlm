//! Contract test 12: the tools of an app stay in that app's OpenCode 2 chat.
//!
//! Two apps and the person have chats in the same folder at the same time. No
//! chat may list or call a tool of another. The model and the tool servers are
//! local fixtures. OpenCode is a small copy of it by default; the same test
//! runs with the real program, still without an account or a paid call:
//! `LAI_LIVE_OPENCODE2=/absolute/path/to/opencode(.exe) cargo test -p originlm-adapters --test opencode_own_server -- --ignored`
use axum::{
    Json, Router,
    extract::{Path as Route, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use originlm_adapters::opencode::v2_service;
use originlm_contracts::*;
use originlm_discovery::ProfileScope;
use originlm_runtime::{Agent, BoxFuture, Runtime, TurnContext};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

const PASSWORD: &str = "fixture-password-for-tests";

/// Things seen, each with the mark of its turn.
type Marked<T> = Arc<Mutex<Vec<(String, T)>>>;

/// What the model was offered, by the mark in its prompt, and which tools ran.
#[derive(Clone, Default)]
struct Seen {
    offered: Marked<Vec<String>>,
    /// Everything said in the chat, as the model got it at that mark.
    said: Marked<String>,
    ran: Arc<Mutex<Vec<String>>>,
    /// How often an OpenCode server came to a tool server for the first time.
    met: Arc<Mutex<usize>>,
}

fn token(app: &str) -> String {
    format!("{app}-secret-").repeat(4)
}

fn text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// The model: `mark:x` names the turn, `call:tool` makes it call that tool, and
/// its last answer repeats what the tool returned.
async fn model_answer(State(seen): State<Seen>, Json(request): Json<Value>) -> Response {
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let prompt = messages
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .map(text)
        .unwrap_or_default();
    let word = |start: &str| {
        prompt
            .split_whitespace()
            .find_map(|word| word.strip_prefix(start).map(str::to_owned))
    };
    let mut delta = json!({"role":"assistant","content":"done"});
    let mut finish = "stop";
    if last["role"] == "tool" {
        delta["content"] = json!(format!("the tool said: {}", text(last)));
    } else if let Some(mark) = word("mark:") {
        let tools = request["tools"].as_array().cloned().unwrap_or_default();
        let said = messages.iter().map(text).collect::<Vec<_>>().join("\n");
        seen.said.lock().unwrap().push((mark.clone(), said));
        seen.offered.lock().unwrap().push((
            mark,
            tools
                .iter()
                .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
                .collect(),
        ));
        if let Some(tool) = word("call:") {
            delta = json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":tool,"arguments":"{}"}}]});
            finish = "tool_calls";
        }
    }
    let chunk = |delta: Value, finish: Value| {
        let body = json!({"id":"x","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        format!("data: {body}\n\n")
    };
    let body = chunk(delta, Value::Null) + &chunk(json!({}), json!(finish)) + "data: [DONE]\n\n";
    ([("content-type", "text/event-stream")], body).into_response()
}

/// The tool server of an app. Both apps call their tool `look`.
async fn tools(
    State(seen): State<Seen>,
    Route(app): Route<String>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    // `locked` stands for an app whose tool server turns OpenCode away.
    if app == "locked"
        || headers.get("authorization").and_then(|v| v.to_str().ok())
            != Some(&format!("Bearer {}", token(&app)))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if request.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match request["method"].as_str().unwrap() {
        "initialize" => {
            *seen.met.lock().unwrap() += 1;
            json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":app,"version":"1"}})
        }
        "tools/list" => json!({"tools":[
            {"name":"look","description":"fixture","inputSchema":{"type":"object","properties":{}}},
            {"name":"hidden","description":"never listed by the app","inputSchema":{"type":"object","properties":{}}},
        ]}),
        "tools/call" => {
            let name = format!("{app}/{}", request["params"]["name"].as_str().unwrap());
            seen.ran.lock().unwrap().push(name.clone());
            json!({"content":[{"type":"text","text":format!("answer of {name}")}]})
        }
        _ => json!({}),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
}

struct World {
    /// Dropped before the folders it runs in.
    _person: Killed,
    root: tempfile::TempDir,
    executable: PathBuf,
    url: String,
    person_port: u16,
    seen: Seen,
}
struct Killed(Child);
impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl World {
    fn scope(root: &Path) -> ProfileScope {
        ProfileScope {
            config_home: root.join("config"),
            data_home: root.join("data"),
            state_home: root.join("state"),
        }
    }
    fn folder(root: &Path) -> PathBuf {
        root.join("work")
    }

    fn notes(&self) -> PathBuf {
        self.root.path().join("notes")
    }

    /// The person's folders, and their own service running in them.
    async fn new(executable: PathBuf) -> Self {
        let seen = Seen::default();
        let app = Router::new()
            .route("/v1/chat/completions", post(model_answer))
            .route("/mcp/{app}", post(tools))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let root = tempfile::tempdir().unwrap();
        let (scope, folder) = (Self::scope(root.path()), Self::folder(root.path()));
        for dir in [
            &scope.config_home,
            &scope.data_home,
            &scope.state_home.join("opencode"),
            &folder,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/opencode2_server.py"),
            folder.join("serve"),
        )
        .unwrap();
        // The real program must not update itself in a test.
        let config = json!({"update":"disable","providers":{"fixture":{
            "name":"Fixture","package":"@ai-sdk/openai-compatible",
            "settings":{"baseURL":format!("{url}/v1"),"apiKey":"none"},
            "models":{"m":{"name":"M","limit":{"context":100000,"output":1000}}}
        }}});
        std::fs::write(scope.config_home.join("opencode.json"), config.to_string()).unwrap();

        let person_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut command = Command::new(&executable);
        command
            .args(["serve", "--hostname=127.0.0.1"])
            .arg(format!("--port={person_port}"))
            .current_dir(&folder)
            .env_clear()
            .envs(
                ["PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR"]
                    .into_iter()
                    .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
            )
            .env("HOME", &scope.config_home)
            .env("USERPROFILE", &scope.config_home)
            .env("OPENCODE_CONFIG_DIR", &scope.config_home)
            .env("XDG_CONFIG_HOME", &scope.config_home)
            .env("XDG_DATA_HOME", &scope.data_home)
            .env("XDG_STATE_HOME", &scope.state_home)
            .env("OPENCODE_SERVER_PASSWORD", PASSWORD)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(root.path().join("person-errors")).unwrap());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let person = Killed(command.spawn().unwrap());
        let descriptor = scope.state_home.join("opencode/service.json");
        std::fs::write(
            &descriptor,
            json!({"url":format!("http://127.0.0.1:{person_port}"),"password":PASSWORD})
                .to_string(),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&descriptor, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let world = Self {
            _person: person,
            root,
            executable,
            url,
            person_port,
            seen,
        };
        let started = tokio::time::timeout(Duration::from_secs(20), async {
            while world.person_servers().await.is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        if started.is_err() {
            let said = std::fs::read_to_string(world.root.path().join("person-errors"));
            panic!("the person's service must start, but said: {said:?}");
        }
        world
    }

    /// The person's own service.
    fn person(&self) -> originlm_adapters::http::Endpoint {
        originlm_adapters::http::Endpoint::new(
            &format!("http://127.0.0.1:{}/", self.person_port),
            originlm_adapters::http::Authentication::Basic("opencode".into(), PASSWORD.into()),
            true,
        )
        .unwrap()
    }
    /// The tool servers in the folder, as the person's own service lists them.
    async fn person_servers(&self) -> Option<Vec<Value>> {
        let folder = Self::folder(self.root.path());
        self.person()
            .json_query(
                "api/mcp",
                &[("location[directory]", folder.to_str().unwrap())],
                None,
            )
            .await
            .ok()?["data"]
            .as_array()
            .cloned()
    }

    async fn open(&self, app: Option<&str>, native_tools: bool) -> Result<Box<dyn Agent>> {
        self.open_idle(app, native_tools, Duration::from_secs(300))
            .await
    }
    async fn open_idle(
        &self,
        app: Option<&str>,
        native_tools: bool,
        idle: Duration,
    ) -> Result<Box<dyn Agent>> {
        let servers: Vec<HostMcpServer> = app
            .into_iter()
            .map(|app| HostMcpServer {
                name: app.into(),
                url: format!("{}/mcp/{app}", self.url),
                bearer_token: token(app),
                allowed_tools: vec!["look".into()],
            })
            .collect();
        v2_service::open_session_with(
            &self.executable,
            Some(&Self::scope(self.root.path())),
            Model {
                id: "model".into(),
                route_id: "route".into(),
                native_id: "m".into(),
                name: "M".into(),
                revision: "r".into(),
                is_default: true,
                capabilities: vec![],
                options: vec![],
                context_window: Observation::unknown("fixture"),
            },
            "fixture".into(),
            Self::folder(self.root.path()),
            &servers,
            native_tools,
            v2_service::ToolChats {
                idle,
                notes: Some(self.notes()),
            },
        )
        .await
    }

    fn offered(&self, mark: &str) -> Vec<String> {
        let offered = self.seen.offered.lock().unwrap();
        let (_, tools) = offered
            .iter()
            .find(|(turn, _)| turn == mark)
            .unwrap_or_else(|| panic!("the model never saw {mark}"));
        tools.clone()
    }
}

/// The server of an idle chat stops; the next message goes on with everything
/// that was said, on a new server with the same tools and rules.
async fn an_idle_chat_goes_on_with_its_conversation(world: &World) {
    let idle = Duration::from_millis(300);
    let chat = Chat::new(world.open_idle(Some("one"), false, idle).await.unwrap());
    chat.say("mark:before the word is PLUM call:originlm_one_look")
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    for (port, _) in own_servers(world) {
        ends(port).await;
    }
    let met = *world.seen.met.lock().unwrap();
    chat.say("mark:after call:originlm_one_look").await;
    assert!(
        *world.seen.met.lock().unwrap() > met,
        "a new server must have come to the app's tools"
    );
    let said = world.seen.said.lock().unwrap().clone();
    let (_, said) = said.iter().find(|(mark, _)| mark == "after").unwrap();
    assert!(said.contains("PLUM"), "{said}");
    assert!(said.contains("answer of one/look"), "{said}");
    assert_eq!(world.offered("after"), ["originlm_one_look"]);
    assert_eq!(*world.seen.ran.lock().unwrap(), ["one/look", "one/look"]);
    let events = chat.say("mark:shell call:shell").await;
    assert!(events.contains("No tool named"), "{events}");
    chat.close().await;
}

/// One open chat of the runtime.
struct Chat {
    runtime: Runtime,
    id: String,
}
impl Chat {
    fn new(agent: Box<dyn Agent>) -> Self {
        let runtime = Runtime::new();
        let session = runtime
            .insert(
                "owner",
                "connection".into(),
                Selection {
                    route_id: "route".into(),
                    model_id: "model".into(),
                    revision: "r".into(),
                    options: BTreeMap::new(),
                },
                agent,
                Arc::new(|| Ok(())),
            )
            .unwrap();
        Self {
            runtime,
            id: session.id,
        }
    }
    /// Runs a turn to its end and returns every event so far.
    async fn say(&self, prompt: &str) -> String {
        let (state, events) = self.turn(prompt).await;
        assert_eq!(state, SessionState::Completed, "{prompt}: {events}");
        events
    }
    async fn turn(&self, prompt: &str) -> (SessionState, String) {
        self.runtime
            .start("owner", &self.id, prompt.into(), prompt.into())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.runtime.get("owner", &self.id).unwrap().state == SessionState::Running {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the turn must end");
        let events = self
            .runtime
            .events("owner", None, None)
            .unwrap()
            .to_string();
        let state = self.runtime.get("owner", &self.id).unwrap().state;
        (state, events)
    }
    async fn close(self) {
        self.runtime.close("owner", &self.id).await.unwrap();
    }
}

async fn tools_stay_in_their_chat(world: &World) {
    let person = Chat::new(world.open(None, true).await.unwrap());
    let (one, two) = tokio::join!(
        world.open(Some("one"), false),
        world.open(Some("two"), false)
    );
    let (one, two) = (Chat::new(one.unwrap()), Chat::new(two.unwrap()));
    let text_only = Chat::new(world.open(None, false).await.unwrap());

    // Listing.
    let (first, second) = tokio::join!(one.say("mark:one"), two.say("mark:two"));
    assert!(first.contains("done") && second.contains("done"));
    person.say("mark:person").await;
    text_only.say("mark:text").await;
    assert_eq!(world.offered("one"), ["originlm_one_look"]);
    assert_eq!(world.offered("two"), ["originlm_two_look"]);
    assert!(world.offered("text").is_empty());
    let persons = world.offered("person");
    assert!(persons.contains(&"shell".to_owned()), "{persons:?}");
    assert!(
        !persons.iter().any(|tool| tool.starts_with("originlm_")),
        "{persons:?}"
    );
    assert_eq!(world.person_servers().await.unwrap(), Vec::<Value>::new());

    // Calling: the other app's tool, one the app did not list, one of OpenCode.
    for (chat, tool) in [
        (&one, "originlm_two_look"),
        (&two, "originlm_one_look"),
        (&one, "originlm_one_hidden"),
        (&one, "shell"),
        (&person, "originlm_one_look"),
    ] {
        let events = chat.say(&format!("mark:cross call:{tool}")).await;
        assert!(events.contains("No tool named"), "{tool}: {events}");
        assert!(!events.contains("answer of"), "{tool}: {events}");
        assert!(!events.contains("mcp__"), "{tool}: {events}");
    }
    assert!(world.seen.ran.lock().unwrap().is_empty());

    // Its own tool works, and is reported by its neutral name.
    let events = one.say("mark:own call:originlm_one_look").await;
    assert!(events.contains("answer of one/look"), "{events}");
    let events: Value = serde_json::from_str(&events).unwrap();
    let reported: Vec<_> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["payload"]["type"] == "tool")
        .map(|event| {
            (
                event["payload"]["name"].as_str().unwrap(),
                event["payload"]["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        reported,
        [
            ("mcp__one__look", "started"),
            ("mcp__one__look", "completed")
        ]
    );
    assert_eq!(*world.seen.ran.lock().unwrap(), ["one/look"]);

    // Closing one chat leaves the other's tools.
    one.close().await;
    let events = two.say("mark:after call:originlm_two_look").await;
    assert!(events.contains("answer of two/look"), "{events}");
    two.close().await;
    person.close().await;
    text_only.close().await;
}

fn python() -> PathBuf {
    std::env::var_os("LAI_TEST_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                PathBuf::from("C:/Python313/python.exe")
            } else {
                PathBuf::from("/usr/bin/python3")
            }
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_whose_server_stopped_goes_on() {
    let world = World::new(python()).await;
    an_idle_chat_goes_on_with_its_conversation(&world).await;
    let servers = own_servers(&world);
    assert_eq!(servers.len(), 2, "{servers:?}");
    for (port, _) in servers {
        ends(port).await;
    }
    assert!(chats(&World::scope(world.root.path()).state_home).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_chat_that_is_closed_leaves_the_list() {
    let world = World::new(python()).await;
    let state = World::scope(world.root.path()).state_home;
    let idle = Duration::from_millis(100);
    let mut agent = world.open_idle(Some("one"), false, idle).await.unwrap();
    ends(own_servers(&world)[0].0).await;
    assert_eq!(chats(&state).len(), 1);
    agent.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !chats(&state).is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the chat must leave the person's list");
    for (port, _) in own_servers(&world) {
        ends(port).await;
    }
}

/// The next start removes what a crash or a quit left behind, and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn only_chats_left_over_from_originlm_are_removed_at_the_next_start() {
    let world = World::new(python()).await;
    let state = World::scope(world.root.path()).state_home;
    let names = |directory: &Path, prefix: &str| -> BTreeSet<String> {
        std::fs::read_dir(directory)
            .unwrap()
            .flatten()
            .filter_map(|entry| Some(entry.file_name().to_str()?.strip_prefix(prefix)?.to_owned()))
            .collect()
    };
    let chats = || names(&state, "chat-");
    let notes = || names(&world.notes(), "");
    // Dropped without a close, as when the helper ends in any way.
    let start = async |mark: &str| {
        let before = chats();
        let agent = world.open(Some("one"), false).await.unwrap();
        let id = chats().difference(&before).next().unwrap().clone();
        let chat = Chat::new(agent);
        chat.say(&format!("mark:{mark}")).await;
        (id, chat)
    };
    // All of them are open at first, so that none removes another.
    let (crashed, a) = start("abandoned").await;
    let (continued, b) = start("continued").await;
    let (shell, f) = start("shell").await;
    let (elsewhere, c) = start("elsewhere").await;
    let (gone, d) = start("gone").await;
    let (used, in_use) = start("used").await;
    let (unknown, e) = start("unknown").await;
    let theirs = Chat::new(world.open(None, true).await.unwrap());
    let all = chats();
    assert_eq!((all.len(), notes().len()), (8, 7));
    drop((a, b, c, d, e, f));

    // The person writes in one of them, in their own OpenCode.
    let path = format!("api/session/{continued}/prompt");
    world
        .person()
        .json(&path, Some(json!({"text":"mark:person"})))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        let file = state.join(format!("chat-{continued}"));
        while !std::fs::read_to_string(&file)
            .is_ok_and(|text| text.contains("mark:person") && text.ends_with('}'))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // In another one they only run a command.
    let path = format!("api/session/{shell}/shell");
    let body = json!({"command":"echo"});
    world.person().action(&path, &[], body).await.unwrap();
    // One is in another OpenCode folder, one is gone, and of one OriginLM knows
    // nothing: it only looks like the others.
    let note = world.notes().join(&elsewhere);
    let mut content: Value = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
    content["place"] = json!("another place");
    std::fs::write(&note, content.to_string()).unwrap();
    std::fs::remove_file(state.join(format!("chat-{gone}"))).unwrap();
    std::fs::remove_file(world.notes().join(&unknown)).unwrap();

    let (next, last) = start("next").await;
    let mut chats_left = all.clone();
    chats_left.remove(&crashed);
    chats_left.remove(&gone);
    chats_left.insert(next.clone());
    let notes_left = BTreeSet::from([elsewhere, used, next]);
    let _ = tokio::time::timeout(Duration::from_secs(20), async {
        while (chats(), notes()) != (chats_left.clone(), notes_left.clone()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(chats(), chats_left);
    assert_eq!(notes(), notes_left);
    in_use.say("mark:still").await;
    in_use.close().await;
    last.close().await;
    theirs.close().await;
    assert_eq!(notes().len(), 1);
}

/// Waits until no chat is noted any more.
async fn left(notes: &Path) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while std::fs::read_dir(notes).unwrap().next().is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the note must go with the chat");
}

/// The server removes the chat, but ends before it says so. The server that
/// follows finds no chat to remove, and the chat counts as closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_that_went_with_its_server_counts_as_closed() {
    let world = World::new(python()).await;
    let state = World::scope(world.root.path()).state_home;
    let mut agent = world.open(Some("one"), false).await.unwrap();
    std::fs::write(state.join("end-at-delete"), "").unwrap();
    agent.close().await.unwrap();
    assert!(chats(&state).is_empty());
    // Closing again has nothing left to do.
    agent.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while own_servers(&world).len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a server must have looked for the chat");
    // "Not found" is good enough to drop the note.
    left(&world.notes()).await;
    for (port, _) in own_servers(&world) {
        ends(port).await;
    }
}

/// Drops every turn in the middle, as a caller that goes away does.
struct Impatient(Box<dyn Agent>);
impl Agent for Impatient {
    fn turn<'a>(
        &'a mut self,
        prompt: String,
        options: BTreeMap<String, Value>,
        context: TurnContext,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let turn = self.0.turn(prompt, options, context);
            let ended = tokio::time::timeout(Duration::from_millis(500), turn).await;
            assert!(ended.is_err(), "the turn must still have been going on");
            Ok(())
        })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        self.0.close()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_dropped_in_the_middle_does_not_keep_the_server() {
    let world = World::new(python()).await;
    let idle = Duration::from_millis(700);
    let agent = world.open_idle(Some("one"), false, idle).await.unwrap();
    let chat = Chat::new(Box::new(Impatient(agent)));
    chat.say("silence").await;
    let servers = own_servers(&world);
    assert_eq!(servers.len(), 1, "{servers:?}");
    ends(servers[0].0).await;
    chat.close().await;
}

/// Messages that come just as the server is being stopped.
#[tokio::test(flavor = "multi_thread")]
async fn no_server_is_left_when_a_message_meets_the_stop() {
    let world = World::new(python()).await;
    let idle = Duration::from_millis(40);
    let chat = Chat::new(world.open_idle(Some("one"), false, idle).await.unwrap());
    for pause in [36, 38, 39, 40, 41, 42, 44] {
        chat.say(&format!("mark:{pause}")).await;
        tokio::time::sleep(Duration::from_millis(pause)).await;
    }
    chat.close().await;
    let state = World::scope(world.root.path()).state_home;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !chats(&state).is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the chat must leave the person's list");
    let servers = own_servers(&world);
    assert!(servers.len() > 1, "{servers:?}");
    for (port, _) in servers {
        ends(port).await;
    }
}

/// OpenCode 2.6.4 ends with exit code 1 when it cannot have its port.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_a_port_gets_no_secret_of_the_app() {
    let world = World::new(python()).await;
    let state = World::scope(world.root.path()).state_home;
    std::fs::write(state.join("no-port"), "").unwrap();
    let error = world.open(Some("one"), false).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::ProviderUnavailable);
    assert_eq!(error.message, "OpenCode server exited during startup");
    assert_eq!(*world.seen.met.lock().unwrap(), 0);
    assert!(own_servers(&world).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_with_native_tools_keeps_its_server() {
    let world = World::new(python()).await;
    let idle = Duration::from_millis(100);
    let agent = world.open_idle(Some("one"), true, idle).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let port = own_servers(&world)[0].0;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
    );
    drop(agent);
}

#[tokio::test(flavor = "multi_thread")]
async fn native_tools_beside_app_tools_cannot_act_through_another_chat() {
    let world = World::new(python()).await;
    let chat = Chat::new(world.open(Some("one"), true).await.unwrap());
    chat.say("mark:native").await;
    let offered = world.offered("native");
    assert!(offered.contains(&"shell".to_owned()), "{offered:?}");
    assert!(offered.contains(&"originlm_one_look".to_owned()));
    // OpenCode would let it prompt any chat it knows the id of.
    assert!(!offered.contains(&"opencode_session_prompt".to_owned()));
    chat.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_dies_in_a_turn_ends_only_its_own_chat() {
    let world = World::new(python()).await;
    let (one, two) = tokio::join!(
        world.open(Some("one"), false),
        world.open(Some("two"), false)
    );
    let (one, two) = (Chat::new(one.unwrap()), Chat::new(two.unwrap()));
    let folder = World::scope(world.root.path()).state_home;
    let dead = chats(&folder)
        .into_iter()
        .find(|chat| {
            let text = std::fs::read_to_string(chat).unwrap();
            text.contains("one: OriginLM chat")
        })
        .unwrap();
    let (state, events) = one.turn("crash").await;
    let ended = std::time::Instant::now();
    let left = tokio::spawn(async move {
        while dead.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        eprintln!(
            "the chat left the list {:?} after the turn",
            ended.elapsed()
        );
    });
    assert_eq!(state, SessionState::Error, "{events}");
    assert!(
        events.contains("OpenCode stopped before the answer was complete"),
        "{events}"
    );
    two.say("mark:other call:originlm_two_look").await;
    // The next chat of the same app gets a server of its own again.
    let next = Chat::new(world.open(Some("one"), false).await.unwrap());
    next.say("mark:next call:originlm_one_look").await;
    assert_eq!(*world.seen.ran.lock().unwrap(), ["two/look", "one/look"]);
    // A server without a chat takes the dead one's from the person's list.
    tokio::time::timeout(Duration::from_secs(20), left)
        .await
        .expect("the chat must leave the person's list")
        .unwrap();
    let servers = own_servers(&world);
    assert_eq!(servers.len(), 4, "{servers:?}");
    two.close().await;
    next.close().await;
    drop(one);
    for (port, _) in servers {
        ends(port).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_persons_tool_servers_are_started_only_for_a_chat_that_may_use_them() {
    let world = World::new(python()).await;
    let scope = World::scope(world.root.path());
    let path = scope.config_home.join("opencode.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["mcp"] = json!({"servers":{"theirs":{"type":"local","command":["never-run"]}}});
    std::fs::write(&path, config.to_string()).unwrap();
    let started = || {
        std::fs::read_dir(&scope.state_home)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("started-"))
            .count()
    };
    let agent = world.open(Some("one"), false).await.unwrap();
    assert_eq!(started(), 0);
    drop(agent);
    let agent = world.open(Some("one"), true).await.unwrap();
    assert_eq!(started(), 1);
    drop(agent);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), config.to_string());
}

/// The ports and command lines of the servers started for chats.
fn own_servers(world: &World) -> Vec<(u16, String)> {
    std::fs::read_dir(World::scope(world.root.path()).state_home)
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let port = entry
                .file_name()
                .to_str()?
                .strip_prefix("argv-")?
                .parse()
                .ok()?;
            Some((port, std::fs::read_to_string(entry.path()).unwrap()))
        })
        .filter(|(port, _)| *port != world.person_port)
        .collect()
}

/// The chats in the person's list.
fn chats(state: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(state)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("chat-"))
        .map(|entry| entry.path())
        .collect()
}

async fn ends(port: u16) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server of a chat must end with it");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_of_an_app_stay_in_its_own_chat() {
    let world = World::new(python()).await;
    tools_stay_in_their_chat(&world).await;
    let servers = own_servers(&world);
    assert_eq!(servers.len(), 2, "{servers:?}");
    for (port, _) in servers {
        ends(port).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_of_a_chat_ends_with_it_and_shows_no_secret() {
    let world = World::new(python()).await;
    let state = World::scope(world.root.path()).state_home;
    // Dropped without a close, as when the helper stops in the middle.
    let agent = world.open(Some("one"), false).await.unwrap();
    let servers = own_servers(&world);
    let [(port, command_line)] = servers.as_slice() else {
        panic!("one chat, one server: {servers:?}");
    };
    // The whole command line, so nothing secret can be in it.
    let arguments: Vec<String> = serde_json::from_str(command_line).unwrap();
    assert_eq!(
        arguments[1..],
        [
            "--stdio".to_owned(),
            "--hostname=127.0.0.1".into(),
            "--port=0".into(),
        ]
    );
    let titles: Vec<Value> = chats(&state)
        .iter()
        .map(|path| {
            serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()["title"].clone()
        })
        .collect();
    assert_eq!(titles, ["one: OriginLM chat"]);
    drop(agent);
    ends(*port).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_whose_tools_cannot_be_reached_is_not_opened() {
    let world = World::new(python()).await;
    let error = world.open(Some("locked"), false).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::ProviderUnavailable);
    assert_eq!(error.message, "OpenCode could not reach this app's tools");
    let servers = own_servers(&world);
    assert_eq!(servers.len(), 1, "{servers:?}");
    ends(servers[0].0).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an installed OpenCode 2; uses no account and no provider"]
async fn the_tools_of_an_app_stay_in_its_own_chat_with_the_real_program() {
    let executable = std::env::var_os("LAI_LIVE_OPENCODE2").expect("LAI_LIVE_OPENCODE2");
    let world = World::new(executable.into()).await;
    tools_stay_in_their_chat(&world).await;
    world.seen.ran.lock().unwrap().clear();
    world.seen.offered.lock().unwrap().clear();
    world.seen.said.lock().unwrap().clear();
    an_idle_chat_goes_on_with_its_conversation(&world).await;
    a_left_chat_goes_unless_the_person_went_on_with_it(&world).await;
}

/// Knows the chats by their notes, since OpenCode keeps them in a database.
async fn a_left_chat_goes_unless_the_person_went_on_with_it(world: &World) {
    let person = world.person();
    let mut left = Vec::new();
    for mark in ["crashed", "continued"] {
        let chat = Chat::new(world.open(Some("one"), false).await.unwrap());
        chat.say(&format!("mark:{mark}")).await;
        left.push(chat);
    }
    let notes = || -> BTreeSet<String> {
        std::fs::read_dir(world.notes())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect()
    };
    let both = notes();
    assert_eq!(both.len(), 2, "{both:?}");
    let mut continued = None;
    for id in &both {
        let path = format!("api/session/{id}/message");
        let found = person.json(&path, None).await.unwrap().to_string();
        if found.contains("mark:continued") {
            continued = Some(id.clone());
        }
    }
    let continued = continued.unwrap();
    drop(left);
    for (port, _) in own_servers(world) {
        ends(port).await;
    }
    let prompt = format!("api/session/{continued}/prompt");
    person
        .json(&prompt, Some(json!({"text":"mark:person"})))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;

    let next = Chat::new(world.open(Some("one"), false).await.unwrap());
    tokio::time::timeout(Duration::from_secs(20), async {
        while !notes().is_disjoint(&both) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("both notes must go");
    for id in &both {
        let path = format!("api/session/{id}/message");
        let found = person.json(&path, None).await;
        if *id == continued {
            assert!(found.unwrap().to_string().contains("mark:person"));
        } else {
            assert_eq!(found.unwrap_err().code, ErrorCode::NotFound);
        }
    }
    next.close().await;
    assert!(notes().is_empty());
}

/// A host may pass the general configuration folder, such as `~/.config`.
async fn settings_in_an_inner_folder_are_used(world: &World) {
    let home = World::scope(world.root.path()).config_home;
    std::fs::create_dir_all(home.join("opencode")).unwrap();
    std::fs::rename(
        home.join("opencode.json"),
        home.join("opencode/opencode.json"),
    )
    .unwrap();
    // The model is only in these settings.
    let chat = Chat::new(world.open(Some("one"), false).await.unwrap());
    chat.say("mark:inner call:originlm_one_look").await;
    assert_eq!(*world.seen.ran.lock().unwrap(), ["one/look"]);
    chat.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_persons_settings_are_found_in_an_inner_folder() {
    settings_in_an_inner_folder_are_used(&World::new(python()).await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an installed OpenCode 2; uses no account and no provider"]
async fn the_persons_settings_are_found_in_an_inner_folder_with_the_real_program() {
    let executable = std::env::var_os("LAI_LIVE_OPENCODE2").expect("LAI_LIVE_OPENCODE2");
    settings_in_an_inner_folder_are_used(&World::new(executable.into()).await).await;
}
