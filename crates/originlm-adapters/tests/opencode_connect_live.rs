//! Live OpenCode 2 session creation through the discovered command shim.
//! Run with:
//! `OPENCODE_WRAPPER=/absolute/path/to/opencode.cmd cargo test -p originlm-adapters --test opencode_connect_live -- --ignored`
use originlm_adapters::opencode;
use originlm_contracts::*;
use std::path::Path;

fn model() -> Model {
    Model {
        id: "model_test".into(),
        route_id: "route_test".into(),
        native_id: "pulse-alpha-free".into(),
        name: "Pulse Alpha Free".into(),
        revision: "2.2.5".into(),
        is_default: true,
        capabilities: vec![],
        options: vec![],
        context_window: Observation::unknown("fixture"),
    }
}

#[tokio::test]
#[ignore = "requires a running OpenCode 2 service and a discovered wrapper"]
async fn wrapper_is_resolved_before_the_version_probe() {
    let wrapper = std::env::var("OPENCODE_WRAPPER").expect("OPENCODE_WRAPPER");
    let root = tempfile::tempdir().unwrap();
    let mut agent = opencode::open_session(
        Path::new(&wrapper),
        None,
        model(),
        "opencode".into(),
        root.path().into(),
        false,
        None,
        &[],
        opencode::OwnTools::Forbidden,
        None,
    )
    .await
    .expect("open session");
    let _ = agent.close().await;
}
