//! A saved login belongs to the program that made it. Google's terms forbid
//! using Antigravity's "within third-party software ... outside the official
//! Antigravity runtime", and other providers say the same of theirs, so
//! OriginLM reads none and calls no provider with one.
use originlm_adapters::native_clients::{
    client::probe,
    config::{NativeProfile, NativeProvider},
};
use std::{
    io::Write as _,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const PROBE: &str = "ORIGINLM_TEST_PROBE_CHILD";

/// A CLI profile holding a usable (synthetic) token file. A probe that reads it
/// and calls Google goes through the proxy below, which counts the connection.
#[tokio::test]
async fn a_probe_makes_no_request_of_its_own_with_a_saved_sign_in() {
    if std::env::var_os(PROBE).is_some() {
        probe_a_saved_sign_in().await;
        return;
    }
    // Tests may not change their own environment, so the probe runs in a copy of
    // this test whose proxy settings lead to the listener below.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            seen.fetch_add(1, Ordering::SeqCst);
            let mut stream = stream;
            let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n");
        }
    });
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "a_probe_makes_no_request_of_its_own_with_a_saved_sign_in",
        ])
        .env(PROBE, "1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    for name in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        child.env(name, &proxy);
    }
    let output = child.output().unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no request of its own");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

async fn probe_a_saved_sign_in() {
    let home = tempfile::tempdir().unwrap();
    let profile_home = home.path().join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&profile_home).unwrap();
    std::fs::write(
        profile_home.join("antigravity-oauth-token"),
        r#"{"token":{"access_token":"synthetic","expiry":"2999-01-01T00:00:00Z"}}"#,
    )
    .unwrap();
    let executable = home
        .path()
        .join(if cfg!(windows) { "agy.exe" } else { "agy" });
    let profile = NativeProfile {
        id: "connection".into(),
        label: "antigravity".into(),
        provider: NativeProvider::Antigravity,
        executable: executable.clone(),
        profile_home: profile_home.clone(),
        auth_method: None,
        billing: None,
    };
    let located = originlm_discovery::LocatedClient {
        provider_id: "antigravity".into(),
        profile_home,
        executable: Some(executable),
        executable_identity: None,
        scope: None,
    };
    let outcome = probe(&profile, &located, "connection", "route", None).await;

    assert_eq!(
        outcome.expect_err("nothing is started or read").message,
        "Antigravity comes with the next OriginLM version."
    );
}

fn sources(directory: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// OriginLM reads no saved login of another program and calls no provider with
/// one, so no crate's code names where those logins are kept or the usage
/// calls that take them.
#[test]
fn no_code_names_another_programs_saved_login_or_its_usage_calls() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![];
    for entry in std::fs::read_dir(crates).unwrap().flatten() {
        sources(&entry.path().join("src"), &mut files);
    }
    // In a packaged crate there are no sibling sources to read.
    for file in files {
        // The file watcher only notices that these names changed.
        if file.ends_with("originlm-platform/src/watcher.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for forbidden in [
            "gemini:antigravity",
            "antigravity-oauth-token",
            "antigravityUnifiedStateSync",
            "retrieveUserQuotaSummary",
            "antigravity/hub/",
            // Claude Code
            "\".credentials.json\"",
            "claudeAiOauth",
            "api/oauth/usage",
            // Gemini CLI
            "oauth_creds.json",
            "cloudcode-pa",
            // GitHub Copilot and the gh CLI
            "copilot_internal",
            "\"auth\", \"token\"",
            // Cursor
            "cursorAuth/accessToken",
            "api2.cursor.sh",
            // Pi
            "openrouter.ai/api/v1/key",
        ] {
            assert!(
                !text.contains(forbidden),
                "{} names {forbidden}",
                file.display()
            );
        }
    }
}

/// Every request and handshake says it is OriginLM. A provider that answers only
/// another program's name gets no request from OriginLM.
#[test]
fn no_code_gives_another_programs_name_as_its_own() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![];
    for entry in std::fs::read_dir(crates).unwrap().flatten() {
        sources(&entry.path().join("src"), &mut files);
    }
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for (at, call) in text.match_indices(".user_agent(") {
            let named: String = text[at + call.len()..].chars().take(40).collect();
            assert!(
                named.to_lowercase().contains("originlm/"),
                "{} sends another User-Agent: {named}",
                file.display()
            );
        }
        let lower = text.to_lowercase();
        for forbidden in [
            "\"user-agent\"",
            "header::user_agent",
            "claude-cli/",
            "claude-code/2",
            "geminicli/",
            "codex_cli_rs/",
            "\"zed\"",
        ] {
            assert!(
                !lower.contains(forbidden),
                "{} names {forbidden}",
                file.display()
            );
        }
    }
}
