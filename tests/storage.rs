//! The data files: nothing gets lost and Python files keep working.

mod common;

use std::fs;

use axum::http::StatusCode;
use common::TestApp;
use serde_json::{Value, json};

/// Written by version 0.3.x, with the date formats of old and new versions.
const PYTHON_FILE: &str = r#"{
  "configs": [
    {
      "name": "T\u00fcr",
      "slug": "tur",
      "sip_user": "**610",
      "sip_server": "192.168.1.100",
      "sip_port": 5060,
      "caller_name": "Klingel",
      "caller_user": "107",
      "ring_duration": 30.0,
      "local_port": 5062,
      "enabled": true,
      "id": "6d0b2fd8-6a3c-4c44-9d1f-0d2a5f6b7c81",
      "created_at": "2026-01-02T03:04:05.120000Z",
      "last_ring_at": "2026-09-01T10:00:00.000123+00:00",
      "last_ring_status": "completed",
      "note": "from a newer version"
    }
  ]
}"#;

fn saved(app: &TestApp) -> Value {
    serde_json::from_str(&fs::read_to_string(app.path("config.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn reads_and_keeps_python_files() {
    let app = TestApp::new();
    fs::write(app.path("config.json"), PYTHON_FILE).unwrap();

    let config = app.get("/api/configs/tur").await.json();
    assert_eq!(config["name"], "Tür");
    assert_eq!(config["overlap_behavior"], "ignore");
    assert_eq!(config["created_at"], "2026-01-02T03:04:05.120000Z");
    assert_eq!(config["last_ring_at"], "2026-09-01T10:00:00.000123Z");
    let page = app.get("/").await.text;
    assert!(page.contains("2026-09-01 10:00:00 UTC"), "{page}");

    app.call("PUT", "/api/configs/tur", Some(json!({"ring_duration": 5})))
        .await;
    let entry = &saved(&app)["configs"][0];
    assert_eq!(entry["ring_duration"], 5.0);
    assert_eq!(entry["note"], "from a newer version");
    assert!(
        fs::read_to_string(app.path("config.json"))
            .unwrap()
            .starts_with("{\n  \"configs\": [\n    {")
    );
}

#[tokio::test]
async fn one_bad_entry_does_not_hide_the_others() {
    let app = TestApp::new();
    let mut data: Value = serde_json::from_str(PYTHON_FILE).unwrap();
    let mut bad = data["configs"][0].clone();
    bad["slug"] = json!("bad");
    bad["sip_server"] = json!("http://192.168.1.100");
    data["configs"].as_array_mut().unwrap().insert(0, bad);
    fs::write(app.path("config.json"), data.to_string()).unwrap();

    assert_eq!(app.get("/api/configs").await.json()["count"], 1);
    app.create(json!({})).await;
    assert_eq!(saved(&app)["configs"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_damaged_file_is_never_overwritten() {
    let app = TestApp::new();
    fs::write(app.path("config.json"), "{\"configs\": [{\"na").unwrap();
    assert_eq!(app.get("/api/configs").await.json()["count"], 0);
    let body = json!({"name": "a", "sip_user": "1", "sip_server": "h", "caller_name": "c"});
    let response = app.call("POST", "/api/configs", Some(body)).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(response.text.contains("damaged"));
    assert_eq!(
        fs::read_to_string(app.path("config.json")).unwrap(),
        "{\"configs\": [{\"na"
    );

    // An empty file is what a full disk left behind in older versions
    fs::write(app.path("config.json"), "").unwrap();
    app.create(json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_changes_on_two_nodes_are_all_kept() {
    let nodes = [TestApp::new()];
    let nodes = [nodes[0].second_node(), nodes[0].second_node()];
    let nodes = std::sync::Arc::new(nodes);
    assert_eq!(nodes[1].get("/api/configs").await.json()["count"], 0);
    let tasks: Vec<_> = (0..40)
        .map(|i| {
            let nodes = nodes.clone();
            tokio::spawn(async move { nodes[i % 2].create(json!({"name": format!("c{i}")})).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    for node in nodes.iter() {
        assert_eq!(node.get("/api/configs").await.json()["count"], 40);
    }
}

#[tokio::test]
async fn saving_keeps_the_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let app = TestApp::new();
    app.create(json!({})).await;
    fs::set_permissions(app.path("config.json"), fs::Permissions::from_mode(0o640)).unwrap();
    app.create(json!({"name": "b"})).await;
    let mode = fs::metadata(app.path("config.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o640);
}

#[tokio::test]
async fn old_events_are_removed_and_strange_lines_kept() {
    let app = TestApp::with(|s| s.event_retention_days = 30);
    let line = |time: &str, name: &str| {
        format!(
            r#"{{"id":"6d0b2fd8-6a3c-4c44-9d1f-0d2a5f6b7c81","timestamp":"{time}","completed_at":null,"config_id":"6d0b2fd8-6a3c-4c44-9d1f-0d2a5f6b7c81","config_name":"{name}","config_slug":null,"duration":3.0,"duration_actual":null,"result":null,"source_ip":null,"source_user":null,"trigger_type":"ring"}}"#
        )
    };
    let now = jiff::Timestamp::now().to_string();
    let log = format!(
        "{}\nnot json\n\n{}\n",
        line("2020-01-01T00:00:00Z", "old"),
        line(&now, "new")
    );
    fs::write(app.path("events.jsonl"), log).unwrap();

    assert_eq!(app.get("/api/events").await.json()["total"], 2);
    assert_eq!(app.get("/api/events?days=1").await.json()["total"], 1);
    assert_eq!(
        app.get("/api/events?since=2019-01-01T00:00:00")
            .await
            .json()["total"],
        2
    );
    assert_eq!(
        app.get("/api/events?limit=1&offset=1").await.json()["events"][0]["config_name"],
        "old"
    );
    assert!(app.get("/events").await.text.contains("pending"));

    assert_eq!(app.app.events.prune().unwrap(), 1);
    assert_eq!(
        fs::read_to_string(app.path("events.jsonl")).unwrap(),
        format!("not json\n{}\n", line(&now, "new"))
    );
}
