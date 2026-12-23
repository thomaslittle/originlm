use originlm_adapters::claude::parse_metadata;
use originlm_contracts::*;
use serde_json::json;

fn used(window: &UsageWindow) -> String {
    match window.reading.value() {
        Some(reading) => serde_json::to_value(&reading.used)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned(),
        None => panic!("window has no reading"),
    }
}

#[test]
fn claude_oauth_usage_payload_yields_session_weekly_and_scoped_windows() {
    let payload = json!({
        "five_hour":{"utilization":27.0,"resets_at":"2026-11-22T12:00:00.250985+00:00"},
        "seven_day":{"utilization":25.0,"resets_at":"2026-11-28T21:00:00.251004+00:00"},
        "spend":{"enabled":false},
        "extra_usage":{"is_enabled":false},
        "limits":[
            {"kind":"session","percent":27,"resets_at":"2026-11-22T12:00:00.250985+00:00","scope":null},
            {"kind":"weekly_all","percent":25,"resets_at":"2026-11-28T21:00:00.251004+00:00","scope":null},
            {"kind":"weekly_scoped","percent":6,"resets_at":"2026-11-28T21:00:00.251137+00:00","scope":{"model":{"id":null,"display_name":"Fable"}}}]});
    let usage = json!({"rate_limits_available":true,"rate_limits":payload});
    let init = json!({"account":{"subscriptionType":"max"},"models":[],"current_permission_mode":"dontAsk"});
    let report = parse_metadata("c", "r", &init, Some(&usage)).unwrap();
    let windows = &report.quota_pools[0].windows;
    let labels: Vec<_> = windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, ["Session", "Weekly", "Weekly · Fable"]);
    assert_eq!(used(&windows[2]), "6");
}
