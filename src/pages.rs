//! The web UI.

use std::sync::{Arc, LazyLock};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::{Extension, Json};
use minijinja::value::Serde;
use minijinja::{Environment, Value, context};
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

use crate::App;
use crate::events::EventFilter;
use crate::http::{ApiError, Caller, Query, blocking};
use crate::models::{RingConfig, Time};

static TEMPLATES: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut env = Environment::new();
    for (name, source) in [
        ("base.html", include_str!("../templates/base.html")),
        (
            "dashboard.html",
            include_str!("../templates/dashboard.html"),
        ),
        ("events.html", include_str!("../templates/events.html")),
        (
            "config_form.html",
            include_str!("../templates/config_form.html"),
        ),
        (
            "config_detail.html",
            include_str!("../templates/config_detail.html"),
        ),
        ("about.html", include_str!("../templates/about.html")),
    ] {
        env.add_template(name, source)
            .expect("the tests render every template");
    }
    env.add_filter("isoformat", |time: String| time.replace('Z', "+00:00"));
    env.add_filter("datetime", |time: String| {
        time.get(..19)
            .map(|t| t.replace('T', " "))
            .unwrap_or_default()
    });
    env.add_filter("seconds", |seconds: f64| seconds.to_string());
    env.add_filter("badge", |result: String| match result.as_str() {
        "completed" => "badge-success",
        "error" => "badge-error",
        "cancelled" | "timeout" | "busy" => "badge-warning",
        _ => "badge-info",
    });
    env
});

type Page = Result<Html<String>, ApiError>;

fn render(name: &str, context: Value) -> Page {
    let page = TEMPLATES
        .get_template(name)
        .and_then(|template| template.render(context));
    page.map(Html).map_err(|e| ApiError::internal(&e))
}

fn find(app: &App, id: &str) -> Result<RingConfig, ApiError> {
    app.configs
        .get(id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Configuration not found"))
}

pub async fn dashboard(State(app): State<Arc<App>>, Extension(caller): Extension<Caller>) -> Page {
    let active = app.rings.active();
    let configs: Vec<_> = app
        .configs
        .list()
        .iter()
        .map(|config| {
            let (ring_url, cancel_url) = caller.ring_urls(&app, config);
            let is_ringing = active.contains_key(&config.id);
            context! { config => Value::from(Serde(config)), ring_url, cancel_url, is_ringing }
        })
        .collect();
    render(
        "dashboard.html",
        context! { path => "/", configs, active_count => active.len() },
    )
}

pub async fn events(State(app): State<Arc<App>>, mut query: Query) -> Page {
    let limit = query.int("limit", 1, 500).unwrap_or(50) as usize;
    let offset = query.int("offset", 0, i64::MAX).unwrap_or(0) as usize;
    query.finish()?;
    let get = |name| query.get(name).unwrap_or_default().to_owned();
    let filter = |name| {
        query
            .get(name)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let range = query.get("range").unwrap_or("7d").to_owned();
    let hours = match range.as_str() {
        "24h" => Some(24),
        "7d" => Some(7 * 24),
        "30d" => Some(30 * 24),
        _ => None,
    };
    let filter = EventFilter {
        config_id: query
            .get("config_id")
            .and_then(|id| Uuid::parse_str(id).ok()),
        since: hours.map(|hours| Time::seconds_ago(hours * 3600)),
        result: filter("result"),
        trigger_type: filter("trigger_type"),
        limit,
        offset,
    };
    let app2 = app.clone();
    let (events, total) = blocking(move || app2.events.list(&filter)).await?;
    render(
        "events.html",
        context! {
            path => "/events",
            configs => Value::from(Serde(&*app.configs.list())),
            filter_range => range,
            filter_config_id => get("config_id"),
            filter_result => get("result"),
            filter_trigger_type => get("trigger_type"),
            events => Value::from(Serde(&events)), total, limit, offset,
        },
    )
}

pub async fn new_config() -> Page {
    render(
        "config_form.html",
        context! { path => "/config/new", config => (), action => "Create" },
    )
}

pub async fn edit_config(State(app): State<Arc<App>>, Path(id): Path<String>) -> Page {
    render(
        "config_form.html",
        context! { config => Value::from(Serde(find(&app, &id)?)), action => "Update" },
    )
}

pub async fn config_detail(
    State(app): State<Arc<App>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Page {
    let config = find(&app, &id)?;
    let (ring_url, cancel_url) = caller.ring_urls(&app, &config);
    let is_ringing = app.rings.get(config.id).is_some();
    render(
        "config_detail.html",
        context! { config => Value::from(Serde(&config)), ring_url, cancel_url, is_ringing },
    )
}

pub async fn about() -> Page {
    let year = &Time::now().to_string()[..4];
    render(
        "about.html",
        context! { path => "/about", version => env!("CARGO_PKG_VERSION"), year },
    )
}

pub async fn docs() -> Html<&'static str> {
    Html(include_str!("../assets/docs.html"))
}

pub async fn redoc() -> Html<&'static str> {
    Html(include_str!("../assets/redoc.html"))
}

pub async fn openapi() -> Json<JsonValue> {
    static API: LazyLock<JsonValue> = LazyLock::new(|| {
        let mut api: JsonValue =
            serde_json::from_str(include_str!("../assets/openapi.json")).expect("a test reads it");
        api["info"]["version"] = json!(env!("CARGO_PKG_VERSION"));
        api
    });
    Json(API.clone())
}

pub async fn static_file(Path(path): Path<String>, headers: HeaderMap) -> Response {
    const ETAG: &str = concat!("\"", env!("CARGO_PKG_VERSION"), "\"");
    let (kind, content): (_, &'static [u8]) = match path.as_str() {
        "css/main.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../static/css/main.css"),
        ),
        "js/main.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/js/main.js"),
        ),
        "fonts/atkinson-hyperlegible-next-latin.woff2" => (
            "font/woff2",
            include_bytes!("../static/fonts/atkinson-hyperlegible-next-latin.woff2"),
        ),
        "fonts/atkinson-hyperlegible-next-latin-ext.woff2" => (
            "font/woff2",
            include_bytes!("../static/fonts/atkinson-hyperlegible-next-latin-ext.woff2"),
        ),
        "fonts/OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../static/fonts/OFL.txt"),
        ),
        "icons/icons.svg" => ("image/svg+xml", include_bytes!("../static/icons/icons.svg")),
        _ => return ApiError::new(StatusCode::NOT_FOUND, "Not Found").into_response(),
    };
    let cache = [(header::ETAG, ETAG), (header::CACHE_CONTROL, "no-cache")];
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|tag| tag == ETAG)
    {
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    ([(header::CONTENT_TYPE, kind)], cache, content).into_response()
}
