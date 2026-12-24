//! What OriginLM writes down about the OpenCode chats it made for an app's
//! tools, so that one left over from a crash or a quit can be removed later.
//!
//! One file per chat, locked as long as a helper uses the chat; the system
//! gives the lock back when that helper ends in any way. A chat is removed only
//! if it has a note here, nobody holds the note, and nobody but OriginLM wrote
//! in the chat.
use crate::http::Endpoint;
use originlm_contracts::{DomainError, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Starts the id of every message OriginLM sends in such a chat. A message
/// without it is somebody else's.
const OUR_MESSAGE: &str = "msg_originlm_";
/// The longest page of messages that is asked for.
const PAGE: usize = 200;
const MAX_NOTE: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Content {
    session: String,
    /// Which OpenCode folders the chat is in.
    place: String,
}

pub(super) struct Note {
    /// Holds the lock.
    _file: File,
    path: PathBuf,
    session: String,
}

/// The folders that decide where OpenCode keeps its chats.
pub(super) fn place(environment: &BTreeMap<OsString, OsString>) -> String {
    ["XDG_DATA_HOME", "HOME", "USERPROFILE", "LOCALAPPDATA"]
        .into_iter()
        .map(|key| {
            environment
                .get(&OsString::from(key))
                .map(|value| value.to_string_lossy())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn message_id() -> Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| DomainError::new(ErrorCode::ProviderUnavailable, "Random data unavailable"))?;
    Ok(format!("{OUR_MESSAGE}{:032x}", u128::from_be_bytes(random)))
}

fn known_id(id: &str) -> bool {
    id.starts_with("ses_")
        && id.len() < 200
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

impl Note {
    /// Without a note the chat works all the same; it is only never removed
    /// after a crash.
    pub fn create(directory: &Path, place: String, session: &str) -> Option<Self> {
        if !known_id(session) {
            return None;
        }
        fs::create_dir_all(directory).ok()?;
        let path = directory.join(session);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).ok()?;
        file.lock().ok()?;
        let content = Content {
            session: session.into(),
            place,
        };
        file.write_all(&serde_json::to_vec(&content).ok()?).ok()?;
        Some(Self {
            _file: file,
            path,
            session: content.session,
        })
    }
    /// The note of a chat that no helper uses any more.
    fn left(path: PathBuf, place: &str) -> Option<Self> {
        let file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
        file.try_lock().ok()?;
        let mut text = Vec::new();
        (&file).take(MAX_NOTE).read_to_end(&mut text).ok()?;
        let content: Content = serde_json::from_slice(&text).ok()?;
        let named = path.file_name().and_then(|name| name.to_str());
        (known_id(&content.session)
            && named == Some(content.session.as_str())
            && content.place == place)
            .then_some(Self {
                _file: file,
                path,
                session: content.session,
            })
    }
    /// The chat is gone, or is not ours to remove any more.
    pub fn forget(self) {
        let _ = fs::remove_file(&self.path);
    }
    /// Removes the chat, then the note. On an error the note stays, and the
    /// next start tries again.
    pub async fn remove_chat(self, endpoint: &Endpoint) -> Result<()> {
        let id = &self.session;
        endpoint
            .delete_with_confirmed_absence(&format!("api/session/{id}"), &[], |body| {
                body["_tag"] == "SessionNotFoundError" && body["sessionID"] == id.as_str()
            })
            .await?;
        self.forget();
        Ok(())
    }
}

/// Removes the chats that a crash or a quit left in this place.
pub(super) async fn remove_left(directory: &Path, place: &str, endpoint: &Endpoint) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(note) = Note::left(entry.path(), place) else {
            continue;
        };
        let path = format!("api/session/{}/message", note.session);
        let limit = PAGE.to_string();
        let query = [("limit", limit.as_str())];
        let found = endpoint.json_query_limited(&path, &query, None, 8 * 1024 * 1024);
        match found.await {
            Ok(found) => {
                let Some(messages) = found["data"].as_array() else {
                    continue;
                };
                // A shell command or a summary, for one, is the person's.
                let ours = |message: &Value| match message["type"].as_str() {
                    Some("user") => {
                        let id = message["id"].as_str();
                        id.is_some_and(|id| id.starts_with(OUR_MESSAGE))
                    }
                    Some("assistant" | "idle") => true,
                    _ => false,
                };
                if messages.len() < PAGE && messages.iter().all(ours) {
                    let _ = note.remove_chat(endpoint).await;
                } else {
                    // Somebody went on with it in OpenCode, or it is too long
                    // to tell.
                    note.forget();
                }
            }
            // It is gone already.
            Err(error) if error.code == ErrorCode::NotFound => note.forget(),
            Err(_) => {}
        }
    }
}
