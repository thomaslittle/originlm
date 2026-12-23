//! A turn may take as long as it likes while its driver reports. Only silence ends it.
use originlm_contracts::*;
use originlm_runtime::*;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

const MINUTE: Duration = Duration::from_secs(60);

/// Reports `reports` times, one every five minutes, then ends or goes silent.
struct Slow {
    reports: u32,
    then_silent: bool,
    /// Reports through `alive` instead of an event.
    quietly: bool,
}
impl Agent for Slow {
    fn turn<'a>(
        &'a mut self,
        _: String,
        _: BTreeMap<String, Value>,
        cx: TurnContext,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            for _ in 0..self.reports {
                tokio::time::sleep(5 * MINUTE).await;
                if self.quietly {
                    cx.alive();
                } else {
                    cx.emit(EventPayload::TextDelta { text: "x".into() })?;
                }
            }
            if self.then_silent {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// Runs one turn on the paused clock; returns its last state, how long it took
/// and the code of its error event.
async fn run(agent: impl Agent + 'static) -> (SessionState, Duration, Option<String>) {
    let runtime = Runtime::new();
    let session = runtime
        .insert(
            "a",
            "connection".into(),
            Selection {
                route_id: "r".into(),
                model_id: "m".into(),
                revision: "1".into(),
                options: Default::default(),
            },
            Box::new(agent),
            Arc::new(|| Ok(())),
        )
        .unwrap();
    let begun = tokio::time::Instant::now();
    runtime
        .start("a", &session.id, "go".into(), "one".into())
        .await
        .unwrap();
    while runtime.get("a", &session.id).unwrap().state == SessionState::Running {
        assert!(begun.elapsed() < 120 * MINUTE, "the turn never ended");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let events = runtime.events("a", None, None).unwrap();
    let code = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["payload"]["type"] == "error")
        .map(|event| event["payload"]["code"].as_str().unwrap().to_owned());
    (
        runtime.get("a", &session.id).unwrap().state,
        begun.elapsed(),
        code,
    )
}

#[tokio::test(start_paused = true)]
async fn a_long_turn_that_keeps_reporting_goes_on() {
    for quietly in [false, true] {
        let (state, took, error) = run(Slow {
            reports: 8,
            then_silent: false,
            quietly,
        })
        .await;
        assert_eq!((state, error), (SessionState::Completed, None));
        assert!(took >= 40 * MINUTE, "{took:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_turn_ends_ten_minutes_after_its_last_sign_of_life() {
    for (reports, end) in [(0, 10 * MINUTE), (4, 30 * MINUTE)] {
        let (state, took, error) = run(Slow {
            reports,
            then_silent: true,
            quietly: false,
        })
        .await;
        assert_eq!(state, SessionState::Error);
        assert_eq!(error.as_deref(), Some("TIMEOUT"));
        assert!(
            took >= end && took < end + Duration::from_secs(5),
            "{took:?}"
        );
    }
}
