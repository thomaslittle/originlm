//! A chat with an app's tools, on an OpenCode 2 server of its own.
//!
//! One such server takes a few hundred megabytes, so it stops when nobody has
//! written for a while. OpenCode keeps the conversation and its rules in the
//! person's folder; the next message starts a new server, with a new password,
//! that goes on with them.
use super::{chat_notes::Note, client_v2::Client, server::ManagedServer, v2_service};
use originlm_contracts::*;
use originlm_runtime::{Agent, BoxFuture, TurnContext};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, task::JoinHandle};

/// All that is needed to start the server of a chat again.
#[derive(Clone)]
pub(super) struct Origin {
    pub executable: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
    pub directory: String,
    pub provider: String,
    pub model: Model,
    pub servers: Vec<HostMcpServer>,
}
impl Origin {
    async fn start_empty(&self) -> Result<ManagedServer> {
        super::server::start_for_session(
            &self.executable,
            Path::new(&self.directory),
            self.environment.clone(),
        )
        .await
    }
    /// A server that has the app's tools and the model.
    pub async fn start(&self) -> Result<ManagedServer> {
        let mut server = self.start_empty().await?;
        let ready = async {
            v2_service::attach_mcp(&server.endpoint, &self.directory, &self.servers).await?;
            v2_service::wait_for_model(&server.endpoint, &self.provider, &self.model).await
        }
        .await;
        if let Err(error) = ready {
            server.shutdown().await;
            return Err(error);
        }
        Ok(server)
    }
}

pub(super) struct ToolChat {
    origin: Origin,
    client: Client,
    /// Empty while the server is stopped.
    server: Arc<Mutex<Option<ManagedServer>>>,
    idle: Option<Duration>,
    timer: Option<JoinHandle<()>>,
    note: Option<Note>,
}
impl ToolChat {
    /// `idle` is how long the server stays without a message; `None` keeps it
    /// until the chat is closed.
    pub fn new(
        origin: Origin,
        client: Client,
        server: ManagedServer,
        idle: Option<Duration>,
        note: Option<Note>,
    ) -> Self {
        let mut chat = Self {
            origin,
            client,
            server: Arc::new(Mutex::new(Some(server))),
            idle,
            timer: None,
            note,
        };
        chat.start_timer();
        chat
    }
    fn stop_timer(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }
    fn start_timer(&mut self) {
        self.stop_timer();
        let Some(idle) = self.idle else { return };
        // Weak: a dropped chat must not leave its server to this timer.
        let server = Arc::downgrade(&self.server);
        self.timer = Some(tokio::spawn(async move {
            tokio::time::sleep(idle).await;
            let Some(server) = server.upgrade() else {
                return;
            };
            let stopped = server.lock().await.take();
            if let Some(mut stopped) = stopped {
                stopped.shutdown().await;
            }
        }));
    }
    async fn ready(&mut self) -> Result<()> {
        let mut slot = self.server.lock().await;
        if slot.as_mut().is_some_and(|server| !server.exited()) {
            return Ok(());
        }
        let server = self.origin.start().await?;
        self.client.move_to(server.endpoint.clone());
        *slot = Some(server);
        Ok(())
    }
}
impl Agent for ToolChat {
    fn turn<'a>(
        &'a mut self,
        prompt: String,
        options: BTreeMap<String, Value>,
        mut context: TurnContext,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.stop_timer();
            let ready = tokio::select! {
                ready = self.ready() => ready,
                _ = context.cancelled() => {
                    Err(DomainError::new(ErrorCode::Cancelled, "Session cancelled"))
                }
            };
            let result = match ready {
                Ok(()) => self.client.turn(prompt, options, context).await,
                Err(error) => Err(error),
            };
            self.start_timer();
            result
        })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.stop_timer();
            let mut slot = self.server.lock().await;
            if let Some(server) = slot.as_mut()
                && !server.exited()
            {
                match self.client.close().await {
                    Ok(()) => {
                        server.shutdown().await;
                        *slot = None;
                        if let Some(note) = self.note.take() {
                            note.forget();
                        }
                        return Ok(());
                    }
                    Err(error) if !server.exited() => return Err(error),
                    // It ended just now: go on as with a stopped one.
                    Err(_) => {}
                }
            }
            // Only a server can remove the chat from the person's list, and
            // starting one takes longer than a close may: do it behind it.
            if let Some(id) = self.client.leave() {
                let origin = self.origin.clone();
                let note = self.note.take();
                tokio::spawn(async move {
                    if let Ok(mut server) = origin.start_empty().await {
                        let _ = match note {
                            Some(note) => note.remove_chat(&server.endpoint).await,
                            None => {
                                let path = format!("api/session/{id}");
                                server.endpoint.delete(&path, &[]).await
                            }
                        };
                        server.shutdown().await;
                    }
                });
            }
            Ok(())
        })
    }
}
impl Drop for ToolChat {
    fn drop(&mut self) {
        self.stop_timer();
    }
}
