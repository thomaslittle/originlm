//! OpenCode 2.0.23 text transport. Not wired to installed-client launch until
//! catalog authentication and safe startup isolation are independently verified.
use crate::http::Endpoint;
use originlm_contracts::*;
use originlm_runtime::{Agent, BoxFuture, TurnContext};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

const MAX_TEXT: usize = 1024 * 1024;
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolIncompatible,
        "OpenCode 2 returned an invalid text session event",
    )
}
fn stopped() -> DomainError {
    DomainError::new(
        ErrorCode::ProviderUnavailable,
        "OpenCode stopped before the answer was complete",
    )
}
fn safe_id(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() < 200
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        })
        .map(str::to_owned)
        .ok_or_else(invalid)
}
/// Open an explicitly supplied endpoint; does not discover credentials or spawn.
/// Persistent resume and image input are deliberately unadvertised.
pub async fn open(
    endpoint: Endpoint,
    model: Model,
    provider: String,
    permissions: Value,
    directory: String,
) -> Result<Box<dyn Agent>> {
    let title = "OriginLM text session";
    let tools = BTreeMap::new();
    let client = open_with_tools(
        endpoint,
        model,
        provider,
        permissions,
        directory,
        title,
        tools,
    )
    .await?;
    Ok(Box::new(client))
}
/// Like [`open`], for a session with an app's own tools. `title` is what the
/// person sees in OpenCode's list. `app_tools` maps the name OpenCode gives a
/// tool to the name reported to the app.
pub(super) async fn open_with_tools(
    endpoint: Endpoint,
    model: Model,
    provider: String,
    permissions: Value,
    directory: String,
    title: &str,
    app_tools: BTreeMap<String, String>,
) -> Result<Client> {
    let selected = json!({"providerID":provider,"id":model.native_id});
    let response = endpoint.json("api/session", Some(json!({"title":title, "location":{"directory":directory}, "model":selected, "permissions":permissions}))).await?;
    let session = &response["data"];
    let id = safe_id(&session["id"])?;
    // The service adds its default variant to the returned model; compare the
    // fields the caller selected instead of requiring exact object equality.
    let confirmed_model = session["model"]["providerID"] == selected["providerID"]
        && session["model"]["id"] == selected["id"];
    if session["permissions"] != permissions
        || !confirmed_model
        || session["location"]["directory"] != directory
    {
        let _ = endpoint.delete(&format!("api/session/{id}"), &[]).await;
        return Err(DomainError::new(
            ErrorCode::IntegrationRestricted,
            "OpenCode 2 did not confirm the requested model, workspace and permissions",
        ));
    }
    // Tool events are only expected when the session policy allows some tools.
    let tools_allowed = permissions
        .as_array()
        .is_some_and(|rules| rules.iter().any(|rule| rule["effect"] == "allow"));
    let every_tool = permissions[0]["effect"] == "allow";
    Ok(Client {
        marked: !app_tools.is_empty(),
        tools_allowed,
        every_tool,
        app_tools,
        endpoint,
        id: Some(id),
        model,
        provider,
        poisoned: false,
        closing: false,
        seen_messages: BTreeSet::new(),
        last_durable_sequence: None,
    })
}
pub(super) struct Client {
    tools_allowed: bool,
    /// OpenCode's own tools are allowed too (`native_policy`).
    every_tool: bool,
    app_tools: BTreeMap<String, String>,
    /// The messages of this chat get an id that shows whose they are.
    marked: bool,
    endpoint: Endpoint,
    id: Option<String>,
    model: Model,
    provider: String,
    poisoned: bool,
    closing: bool,
    seen_messages: BTreeSet<String>,
    last_durable_sequence: Option<u64>,
}
#[derive(Default)]
struct Block {
    text: String,
    ended: bool,
    started: bool,
}
impl Client {
    /// Goes on with the same conversation on another server.
    pub(super) fn move_to(&mut self, endpoint: Endpoint) {
        self.endpoint = endpoint;
    }
    pub(super) fn session(&self) -> Option<&str> {
        self.id.as_deref()
    }
    /// There is still a conversation to go on with.
    pub(super) fn is_open(&self) -> bool {
        self.id.is_some()
    }
    /// Ends the use of the conversation; the caller removes it.
    pub(super) fn leave(&mut self) -> Option<String> {
        self.closing = true;
        self.id.take()
    }
    async fn interrupt(&self, id: &str) {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.endpoint
                .action(&format!("api/session/{id}/interrupt"), &[], Value::Null),
        )
        .await;
    }
    async fn run(
        &mut self,
        prompt: String,
        options: BTreeMap<String, Value>,
        mut cx: TurnContext,
    ) -> Result<()> {
        if self.poisoned || self.closing {
            return Err(invalid());
        }
        let id = self.id.clone().ok_or_else(invalid)?;
        for (key, value) in &options {
            self.model
                .options
                .iter()
                .find(|option| option.id == *key)
                .ok_or_else(invalid)?
                .validate(value)
                .map_err(|_| invalid())?;
            if key != "variant" {
                return Err(DomainError::new(
                    ErrorCode::OptionUnsupported,
                    "OpenCode 2 option is unsupported",
                ));
            }
        }
        let mut selected = json!({"providerID":self.provider,"id":self.model.native_id});
        if let Some(variant) = options.get("variant") {
            selected["variant"] = variant.clone();
        }
        let model_path = format!("api/session/{id}/model");
        tokio::select! {
            result=self.endpoint.action(&model_path,&[],json!({"model":selected}))=>{result?;},
            _=cx.cancelled()=>return Err(DomainError::new(ErrorCode::Cancelled,"Session cancelled")),
        }
        // The v2 event stream is volatile: connect before admitting the prompt.
        let mut stream = tokio::select! {
            stream=self.endpoint.event_stream("api/event",&[])=>stream?,
            _=cx.cancelled()=>return Err(DomainError::new(ErrorCode::Cancelled,"Session cancelled")),
        };
        let prompt_path = format!("api/session/{id}/prompt");
        let mut message = json!({"text":prompt});
        if self.marked {
            message["id"] = json!(super::chat_notes::message_id()?);
        }
        let response = tokio::select! {
            result=self.endpoint.action(&prompt_path,&[],message)=>result?,
            _=cx.cancelled()=>return Err(DomainError::new(ErrorCode::Cancelled,"Session cancelled")),
        };
        if response["data"]["sessionID"] != id {
            return Err(invalid());
        }
        let mut data = String::new();
        let mut started = false;
        let mut blocks: BTreeMap<(String, u64), Block> = BTreeMap::new();
        let mut active: Option<(String, u64)> = None;
        let mut total = 0usize;
        let mut messages = BTreeSet::new();
        let mut ordinals: BTreeMap<String, u64> = BTreeMap::new();
        let mut calls: BTreeMap<String, String> = BTreeMap::new();
        loop {
            let line=tokio::select! {
                line=tokio::time::timeout(Duration::from_secs(45),stream.line())=>line.map_err(|_|DomainError::new(ErrorCode::Timeout,"OpenCode 2 event stream was silent"))?.map_err(|error|if error.code==ErrorCode::ProviderUnavailable{stopped()}else{error})?,
                _=cx.cancelled()=>return Err(DomainError::new(ErrorCode::Cancelled,"Session cancelled")),
            }.ok_or_else(stopped)?;
            if let Some(part) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(part.trim_start());
                if data.len() > MAX_TEXT {
                    return Err(invalid());
                }
                continue;
            }
            if !line.is_empty() || data.is_empty() {
                continue;
            }
            let event: Value =
                serde_json::from_str(&std::mem::take(&mut data)).map_err(|_| invalid())?;
            let kind = event["type"].as_str().ok_or_else(invalid)?;
            let body = &event["data"];
            if body["sessionID"] != id {
                continue;
            }
            cx.alive();
            if matches!(
                kind,
                "session.execution.started"
                    | "session.execution.succeeded"
                    | "session.execution.failed"
                    | "session.execution.interrupted"
                    | "session.text.started"
                    | "session.text.ended"
            ) {
                // These v2 events are durable within the session aggregate.
                // A replayed old terminal must never complete the new turn.
                let durable = &event["durable"];
                let sequence = durable["seq"].as_u64().ok_or_else(invalid)?;
                if durable["aggregateID"] != id
                    || !durable["version"]
                        .as_u64()
                        .is_some_and(|version| version > 0)
                {
                    return Err(invalid());
                }
                if self
                    .last_durable_sequence
                    .is_some_and(|last| sequence <= last)
                {
                    continue;
                }
                self.last_durable_sequence = Some(sequence);
            }
            if kind == "session.execution.started" {
                if started {
                    return Err(invalid());
                }
                started = true;
                continue;
            }
            // An approval request is never answered here. Tool events are fine
            // when the session policy allows tools: the service runs them.
            if kind == "permission.asked"
                || (kind.starts_with("session.tool.") && !self.tools_allowed)
            {
                return Err(DomainError::new(
                    ErrorCode::IntegrationRestricted,
                    "OpenCode 2 requested a tool this session does not allow",
                ));
            }
            if !started {
                continue;
            }
            match kind {
                "session.tool.input.started" => {
                    if let (Some(call), Some(name)) = (body["id"].as_str(), body["name"].as_str()) {
                        if calls.len() >= 1024 || call.len() > 256 || name.len() > 256 {
                            return Err(invalid());
                        }
                        calls.insert(call.into(), name.into());
                    }
                }
                "session.tool.called" | "session.tool.success" | "session.tool.failed" => {
                    let Some(name) = body["id"].as_str().and_then(|call| calls.get(call)) else {
                        continue;
                    };
                    let reported = match self.app_tools.get(name) {
                        Some(reported) => reported.clone(),
                        None if self.every_tool => name.clone(),
                        // The rules forbid it, and OpenCode answers the model
                        // that there is no such tool. If one ran all the same,
                        // the rules did not hold: stop.
                        None if kind == "session.tool.success" => {
                            return Err(DomainError::new(
                                ErrorCode::IntegrationRestricted,
                                "OpenCode 2 ran a tool this session does not allow",
                            ));
                        }
                        None => continue,
                    };
                    cx.emit(EventPayload::Tool {
                        name: reported,
                        status: match kind {
                            "session.tool.called" => "started",
                            "session.tool.success" => "completed",
                            _ => "failed",
                        }
                        .into(),
                    })?;
                }
                "session.text.started" | "session.text.delta" | "session.text.ended" => {
                    let key = (
                        safe_id(&body["assistantMessageID"])?,
                        body["ordinal"].as_u64().ok_or_else(invalid)?,
                    );
                    // A volatile stream must not replay a previous turn's assistant.
                    if self.seen_messages.contains(&key.0) && !messages.contains(&key.0) {
                        return Err(invalid());
                    }
                    if !blocks.contains_key(&key) {
                        // Ordinals may skip reasoning/tool blocks, but text cannot
                        // go backwards or revisit an earlier assistant message.
                        if ordinals.get(&key.0).is_some_and(|last| key.1 <= *last)
                            || (messages.contains(&key.0)
                                && active.as_ref().is_some_and(|last| last.0 != key.0))
                        {
                            return Err(invalid());
                        }
                        if self.seen_messages.len() >= 4096 && !messages.contains(&key.0) {
                            return Err(invalid());
                        }
                        messages.insert(key.0.clone());
                        self.seen_messages.insert(key.0.clone());
                        ordinals.insert(key.0.clone(), key.1);
                    }
                    // An exact repeated final block adds no output and must not
                    // move the active block backwards.
                    if let Some(block) = blocks.get(&key).filter(|block| block.ended) {
                        if kind == "session.text.ended" && body["text"] == block.text {
                            continue;
                        }
                        return Err(invalid());
                    }
                    if active.as_ref().is_some_and(|previous| {
                        previous != &key && blocks.get(previous).is_some_and(|block| !block.ended)
                    }) {
                        return Err(invalid());
                    }
                    if blocks.len() >= 128 && !blocks.contains_key(&key) {
                        return Err(invalid());
                    }
                    active = Some(key.clone());
                    let block = blocks.entry(key).or_default();
                    if kind == "session.text.started" {
                        if block.started || !block.text.is_empty() {
                            return Err(invalid());
                        }
                        block.started = true;
                        continue;
                    }
                    let text = if kind == "session.text.delta" {
                        body["delta"].as_str()
                    } else {
                        body["text"].as_str()
                    }
                    .ok_or_else(invalid)?;
                    let append = if kind == "session.text.ended" {
                        if !text.starts_with(&block.text) {
                            return Err(invalid());
                        }
                        &text[block.text.len()..]
                    } else {
                        text
                    };
                    total = total
                        .checked_add(append.len())
                        .filter(|total| *total <= MAX_TEXT)
                        .ok_or_else(invalid)?;
                    emit(&cx, append)?;
                    block.text.push_str(append);
                    block.ended = kind == "session.text.ended";
                }
                "session.execution.succeeded" => {
                    if total == 0 || blocks.values().any(|block| !block.ended) {
                        return Err(invalid());
                    }
                    return Ok(());
                }
                "session.execution.failed" => {
                    let error = &body["error"];
                    let message = error["message"]
                        .as_str()
                        .unwrap_or("text generation failed");
                    // Only a provider-reported rejection is evidence that the
                    // OpenCode Go workspace requires a different processing
                    // region. Never infer this from catalog or account data.
                    if error["type"] == "provider.invalid-request"
                        && let Some(restricted) =
                            super::region::global_region_restriction(&self.provider, message)
                    {
                        return Err(restricted);
                    }
                    let status = error["status"].as_u64();
                    let bounded: String = message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(400)
                        .collect();
                    let code = match (error["type"].as_str(), status) {
                        (Some("provider.quota"), _) | (_, Some(402)) | (_, Some(429)) => {
                            ErrorCode::RateLimited
                        }
                        _ => ErrorCode::ProviderUnavailable,
                    };
                    return Err(DomainError::new(code, format!("OpenCode 2: {bounded}")));
                }
                "session.execution.interrupted" => {
                    return Err(DomainError::new(
                        ErrorCode::Cancelled,
                        "OpenCode 2 text generation was interrupted",
                    ));
                }
                _ => {}
            }
        }
    }
}
fn emit(cx: &TurnContext, text: &str) -> Result<()> {
    let mut chunk = String::new();
    for c in text.chars() {
        if chunk.len() + c.len_utf8() > 8192 {
            cx.emit(EventPayload::TextDelta {
                text: std::mem::take(&mut chunk),
            })?;
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        cx.emit(EventPayload::TextDelta { text: chunk })?;
    }
    Ok(())
}
impl Agent for Client {
    fn turn<'a>(
        &'a mut self,
        prompt: String,
        options: BTreeMap<String, Value>,
        cx: TurnContext,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let result = self.run(prompt, options, cx).await;
            if result.is_err() {
                self.poisoned = true;
                if let Some(id) = &self.id {
                    self.interrupt(id).await;
                }
            }
            result
        })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.closing = true;
            if let Some(id) = self.id.as_ref() {
                self.endpoint
                    .delete_with_confirmed_absence(&format!("api/session/{id}"), &[], |body| {
                        body["_tag"] == "SessionNotFoundError"
                            && body["sessionID"] == id.as_str()
                            && body["message"].is_string()
                    })
                    .await?;
                // A failed or dropped DELETE future must retain retry ownership.
                self.id = None;
            }
            Ok(())
        })
    }
}
