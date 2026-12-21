//! The HTTP side: same URLs, answers and data files as the Python version.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{FakePhone, TestApp};
use serde_json::{Value, json};

async fn wait_idle(app: &TestApp) {
    for _ in 0..500 {
        if app.get("/api/active-rings").await.json() == json!({"active": {}}) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("still ringing");
}

#[tokio::test]
async fn create_read_update_delete() {
    let app = TestApp::new();
    assert_eq!(
        app.get("/api/configs").await.json(),
        json!({"configs": [], "count": 0})
    );

    let created = app.create(json!({"name": "Klingel Tür"})).await;
    assert_eq!(created["slug"], "klingel-tur");
    assert_eq!(created["caller_user"], "107");
    assert_eq!(created["ring_duration"].to_string(), "30.0");
    assert_eq!(
        created["ring_url"],
        "http://ring.local:8080/ring/klingel-tur"
    );
    assert_eq!(
        created["cancel_url"],
        "http://ring.local:8080/ring/klingel-tur/cancel"
    );
    let id = created["id"].as_str().unwrap();
    assert_eq!(app.get(&format!("/api/configs/{id}")).await.json(), created);
    assert_eq!(app.get("/api/configs/klingel-tur").await.json(), created);

    let change = json!({"name": "New", "ring_duration": 60});
    let updated = app
        .call("PUT", "/api/configs/klingel-tur", Some(change))
        .await;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.json()["name"], "New");
    assert_eq!(updated.json()["slug"], "klingel-tur");
    assert_eq!(updated.json()["ring_duration"], 60.0);
    assert_eq!(updated.json()["created_at"], created["created_at"]);

    let deleted = app
        .call("DELETE", &format!("/api/configs/{id}"), None)
        .await;
    assert_eq!(
        (deleted.status, deleted.text.as_str()),
        (StatusCode::NO_CONTENT, "")
    );
    let missing = app.get("/api/configs/nope").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        missing.json(),
        json!({"detail": "Configuration not found: nope"})
    );
}

#[tokio::test]
async fn invalid_input_is_explained_like_before() {
    let app = TestApp::new();
    let body = json!({
        "sip_port": "x", "enabled": "maybe", "name": "", "sip_server": "http://a",
        "ring_duration": 900, "overlap_behavior": "no", "caller_name": 5,
    });
    let response = app.call("POST", "/api/configs", Some(body.clone())).await;
    assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
    // Recorded from the Python version
    assert_eq!(
        response.json(),
        json!({"detail": [
            {"type": "string_too_short", "loc": ["body", "name"], "msg": "String should have at least 1 character", "input": "", "ctx": {"min_length": 1}},
            {"type": "missing", "loc": ["body", "sip_user"], "msg": "Field required", "input": body},
            {"type": "value_error", "loc": ["body", "sip_server"], "msg": "Value error, Server must be hostname or IP, not URL", "input": "http://a", "ctx": {"error": {}}},
            {"type": "int_parsing", "loc": ["body", "sip_port"], "msg": "Input should be a valid integer, unable to parse string as an integer", "input": "x"},
            {"type": "string_type", "loc": ["body", "caller_name"], "msg": "Input should be a valid string", "input": 5},
            {"type": "less_than_equal", "loc": ["body", "ring_duration"], "msg": "Input should be less than or equal to 300", "input": 900, "ctx": {"le": 300.0}},
            {"type": "enum", "loc": ["body", "overlap_behavior"], "msg": "Input should be 'ignore', 'extend' or 'replace'", "input": "no", "ctx": {"expected": "'ignore', 'extend' or 'replace'"}},
            {"type": "bool_parsing", "loc": ["body", "enabled"], "msg": "Input should be a valid boolean, unable to interpret input", "input": "maybe"},
        ]})
    );

    // A form of another website can't send JSON as its content type
    let plain = Request::post("/api/configs")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        app.send(plain).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        app.get("/ring/x?duration=&wait=maybe").await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        app.get("/ring/x?duration=nan").await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        app.get("/api/events?limit=0").await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn numbers_and_switches_can_be_strings() {
    let app = TestApp::new();
    let created = app
        .create(json!({"sip_port": "5070", "ring_duration": "2.5", "enabled": "off", "slug": null}))
        .await;
    assert_eq!(created["sip_port"], 5070);
    assert_eq!(created["ring_duration"], 2.5);
    assert_eq!(created["enabled"], false);
    assert_eq!(created["slug"], "front-door");
}

#[tokio::test]
async fn invalid_updates_are_refused_and_not_saved() {
    let app = TestApp::new();
    let created = app.create(json!({})).await;
    for (field, change) in [
        ("sip_server", json!({"sip_server": "http://192.168.1.100"})),
        ("name", json!({"name": null})),
    ] {
        let response = app
            .call("PUT", "/api/configs/front-door", Some(change))
            .await;
        assert_eq!(response.status, StatusCode::BAD_REQUEST);
        assert!(response.json()["detail"].as_str().unwrap().contains(field));
    }
    assert_eq!(app.get("/api/configs/front-door").await.json(), created);
}

#[tokio::test]
async fn slugs_are_unique() {
    let app = TestApp::new();
    app.create(json!({})).await;
    app.create(json!({"name": "Back"})).await;
    let body = json!({"slug": "front-door"});
    let response = app.call("PUT", "/api/configs/back", Some(body)).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        response.json(),
        json!({"detail": "Slug already exists: front-door"})
    );
    // A long name still gives a valid slug
    let long = app
        .create(json!({"name": "x".repeat(80), "slug": null}))
        .await;
    assert_eq!(long["slug"], "x".repeat(50));
}

#[tokio::test]
async fn clone_copies_everything() {
    let app = TestApp::new();
    let source = app
        .create(json!({"overlap_behavior": "extend", "enabled": false, "ring_duration": 7, "local_port": 5099}))
        .await;
    let response = app
        .call("POST", "/api/configs/front-door/clone", None)
        .await;
    assert_eq!(response.status, StatusCode::CREATED);
    let copy = response.json();
    assert_eq!(copy["name"], "Front Door (Copy)");
    assert_eq!(copy["slug"], "front-door-copy");
    for field in [
        "overlap_behavior",
        "enabled",
        "ring_duration",
        "local_port",
        "sip_user",
        "caller_name",
    ] {
        assert_eq!(copy[field], source[field]);
    }
    app.create(json!({"name": "y".repeat(100), "slug": "long"}))
        .await;
    let too_long = app.call("POST", "/api/configs/long/clone", None).await;
    assert_eq!(too_long.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ring_wait_reports_the_result_and_logs_it() {
    let app = TestApp::new();
    let phone = FakePhone::ringing().await;
    let created = app.create(json!({"sip_port": phone.port})).await;

    let response = app.get("/ring/front-door?wait=true&duration=0.2").await;

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.json(),
        json!({
            "status": "completed", "config_id": created["id"],
            "message": "Ring completed for Front Door", "result": "completed",
        })
    );
    let status = app.get("/ring/front-door/status").await.json();
    assert_eq!(
        (&status["status"], &status["result"]),
        (&json!("idle"), &json!("completed"))
    );

    let log = app.get("/api/events?config_id=".to_owned().as_str()).await;
    assert_eq!(log.status, StatusCode::UNPROCESSABLE_ENTITY);
    let log = app
        .get("/api/events?hours=1&result=completed&trigger_type=ring")
        .await
        .json();
    assert_eq!((&log["count"], &log["total"]), (&json!(1), &json!(1)));
    let event = &log["events"][0];
    assert_eq!(event["config_id"], created["id"]);
    assert_eq!(event["source_ip"], "127.0.0.1");
    assert_eq!(event["duration"], 0.2);
    assert!(event["duration_actual"].as_f64().unwrap() >= 0.2);
    assert_eq!(app.get("/api/events?result=busy").await.json()["total"], 0);

    let page = app.get("/events").await;
    assert!(
        page.text.contains("badge-success\">completed"),
        "{}",
        page.text
    );
    assert!(app.get("/").await.text.contains("Last ring:"));
}

#[tokio::test]
async fn overlapping_rings() {
    let app = TestApp::new();
    let phone = FakePhone::ringing().await;
    for (behavior, status) in [
        ("ignore", "already_ringing"),
        ("extend", "extended"),
        ("replace", "started"),
    ] {
        app.create(json!({"name": behavior, "sip_port": phone.port, "overlap_behavior": behavior}))
            .await;
        let url = format!("/ring/{behavior}?duration=20");
        let first = app.get(&url).await.json();
        assert_eq!(first["status"], "started");
        assert_eq!(
            first["message"],
            format!("Ring started for {behavior} (duration=20.0s)")
        );
        assert_eq!(app.get(&url).await.json()["status"], status);
        assert_eq!(
            app.get(&format!("/ring/{behavior}/status")).await.json()["status"],
            "ringing"
        );
        assert_eq!(
            app.get(&format!("/ring/{behavior}/cancel")).await.json()["status"],
            "cancelling"
        );
        wait_idle(&app).await;
        assert_eq!(
            app.get(&format!("/ring/{behavior}/cancel")).await.json()["status"],
            "not_active"
        );
    }
}

#[tokio::test]
async fn test_ring_and_delete_while_ringing() {
    let app = TestApp::new();
    let phone = FakePhone::ringing().await;
    app.create(json!({"sip_port": phone.port})).await;
    let test = app
        .call("POST", "/api/configs/front-door/test?duration=0.1", None)
        .await
        .json();
    assert_eq!(
        (&test["status"], &test["result"]),
        (&json!("completed"), &json!("completed"))
    );
    assert_eq!(
        app.get("/api/events").await.json()["events"][0]["trigger_type"],
        "test"
    );

    app.get("/ring/front-door?duration=20").await;
    assert_eq!(
        app.call("DELETE", "/api/configs/front-door", None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    wait_idle(&app).await;
    assert_eq!(app.get("/api/configs").await.json()["count"], 0);
}

#[tokio::test]
async fn shutdown_stops_the_phone() {
    let app = TestApp::new();
    let phone = FakePhone::ringing().await;
    app.create(json!({"sip_port": phone.port})).await;
    app.get("/ring/front-door?duration=30").await;
    phone.wait_for("INVITE").await;
    app.app.rings.shutdown(Duration::from_secs(3)).await;
    assert_eq!(phone.requests("CANCEL").len(), 1);
}

#[tokio::test]
async fn disabled_and_unknown_configs_do_not_ring() {
    let app = TestApp::new();
    app.create(json!({"enabled": false})).await;
    let disabled = app.get("/ring/front-door").await;
    assert_eq!(disabled.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        disabled.json(),
        json!({"detail": "Configuration is disabled"})
    );
    assert_eq!(app.get("/ring/nope").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn head_never_rings() {
    let app = TestApp::new();
    let phone = FakePhone::ringing().await;
    app.create(json!({"sip_port": phone.port})).await;
    let response = app.call("HEAD", "/ring/front-door", None).await;
    assert_eq!(response.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        app.get("/api/active-rings").await.json(),
        json!({"active": {}})
    );
}

#[tokio::test]
async fn unknown_paths_and_methods() {
    let app = TestApp::new();
    let missing = app.get("/nope").await;
    assert_eq!(
        (missing.status, missing.json()),
        (StatusCode::NOT_FOUND, json!({"detail": "Not Found"}))
    );
    let wrong = app.call("DELETE", "/health", None).await;
    assert_eq!(wrong.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(wrong.json(), json!({"detail": "Method Not Allowed"}));
    let slash = app.get("/ring/x/?duration=5").await;
    assert_eq!(slash.status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        slash.headers["location"],
        "http://ring.local:8080/ring/x?duration=5"
    );
    // Never send a browser to another host
    assert_eq!(
        app.get("//evil.example/")
            .await
            .headers
            .get("location")
            .map(|l| l.to_str().unwrap().starts_with("http://ring.local:8080/")),
        Some(true)
    );
}

#[tokio::test]
async fn auth_protects_all_but_ring_and_health() {
    let app = TestApp::with(|s| {
        s.username = Some("admin".into());
        s.password = Some("s3:cret".into());
    });
    for path in [
        "/",
        "/events",
        "/about",
        "/config/new",
        "/config/x",
        "/api/configs",
        "/api/events",
        "/api/active-rings",
    ] {
        let response = app.get(path).await;
        assert_eq!(response.status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(response.headers["www-authenticate"], "Basic");
        assert_eq!(response.json(), json!({"detail": "Invalid credentials"}));
    }
    assert_eq!(
        app.call("POST", "/api/configs", Some(json!({})))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(app.get("/ring/x").await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        app.get("/health").await.json(),
        json!({"status": "healthy"})
    );

    // admin:s3:cret and admin:wrong
    for (credentials, status) in [
        ("YWRtaW46czM6Y3JldA==", 200),
        ("YWRtaW46d3Jvbmc=", 401),
        ("%%%", 401),
    ] {
        let request = Request::get("/api/configs")
            .header("authorization", format!("Basic {credentials}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.send(request).await.status, status);
    }
}

#[tokio::test]
async fn urls_behind_a_reverse_proxy() {
    let request = || {
        Request::get("/api/configs")
            .header("host", "ring.example")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap()
    };
    // The proxy on the same host is trusted, others only when they are configured
    let app = TestApp::new();
    app.create(json!({})).await;
    let url = |v: Value| v["configs"][0]["ring_url"].as_str().unwrap().to_owned();
    assert_eq!(
        url(app.send(request()).await.json()),
        "https://ring.example/ring/front-door"
    );

    let app = TestApp::with(|s| s.forwarded_allow_ips = "10.0.0.0/8, 192.168.1.5".into());
    app.create(json!({})).await;
    assert_eq!(
        url(app.send(request()).await.json()),
        "http://ring.example/ring/front-door"
    );

    let app = TestApp::with(|s| s.base_url = Some("https://sipring.example/".into()));
    app.create(json!({})).await;
    assert_eq!(
        url(app.send(request()).await.json()),
        "https://sipring.example/ring/front-door"
    );
}

#[tokio::test]
async fn pages_render_and_escape() {
    let app = TestApp::new();
    assert!(app.get("/").await.text.contains("No configurations yet"));
    let evil = "<script>alert(1)</script>";
    let created = app
        .create(json!({"name": evil, "slug": "evil", "overlap_behavior": "extend"}))
        .await;
    let id = created["id"].as_str().unwrap();
    for (path, expected) in [
        ("/", "data-ring-badge hidden"),
        ("/events", "No events found"),
        ("/config/new", "Create Ring Configuration"),
        ("/config/evil", id),
        ("/config/evil", "30 seconds"),
        ("/", "data-active-message>0 rings currently active"),
        ("/config/evil/edit", r#"<option value="extend" selected>"#),
        ("/about", concat!("Version ", env!("CARGO_PKG_VERSION"))),
        ("/docs", "/openapi.json"),
        ("/redoc", "/openapi.json"),
    ] {
        let page = app.get(path).await;
        assert_eq!(page.status, StatusCode::OK, "{path}: {}", page.text);
        assert_eq!(page.headers["content-type"], "text/html; charset=utf-8");
        assert!(page.text.contains(expected), "{path}: {}", page.text);
        assert!(!page.text.contains(evil), "{path}");
    }
    assert_eq!(
        app.get("/config/nope").await.json(),
        json!({"detail": "Configuration not found"})
    );
    for (path, kind) in [
        ("/static/css/main.css", "text/css; charset=utf-8"),
        ("/static/js/main.js", "text/javascript; charset=utf-8"),
        (
            "/static/fonts/atkinson-hyperlegible-next-latin.woff2",
            "font/woff2",
        ),
        (
            "/static/fonts/atkinson-hyperlegible-next-latin-ext.woff2",
            "font/woff2",
        ),
        ("/static/fonts/OFL.txt", "text/plain; charset=utf-8"),
        ("/static/icons/icons.svg", "image/svg+xml"),
    ] {
        let file = app.get(path).await;
        assert_eq!(file.headers["content-type"], kind);
        let cached = Request::get(path).header("if-none-match", &file.headers["etag"]);
        assert_eq!(
            app.send(cached.body(Body::empty()).unwrap()).await.status,
            StatusCode::NOT_MODIFIED
        );
    }
}

#[tokio::test]
async fn openapi_lists_the_real_endpoints() {
    let app = TestApp::new();
    let api = app.get("/openapi.json").await.json();
    assert_eq!(api["info"]["version"], env!("CARGO_PKG_VERSION"));
    for (path, methods) in api["paths"].as_object().unwrap() {
        for method in methods.as_object().unwrap().keys() {
            let url = path.replace("{id_or_slug}", "nope");
            let response = app.call(&method.to_uppercase(), &url, None).await;
            assert_ne!(
                response.text, r#"{"detail":"Not Found"}"#,
                "{method} {path}"
            );
            assert_ne!(
                response.status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path}"
            );
        }
    }
}
