//! The JSON API.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Extension, Json};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{ApiError, Caller, Query, blocking};
use crate::App;
use crate::check::{self, FieldError};
use crate::events::EventFilter;
use crate::models::{Overlap, RingConfig, RingEvent, Time};
use crate::rings::ActiveCall;
use crate::storage::StorageError;

type Shared = State<Arc<App>>;
type Answer<T> = Result<Json<T>, ApiError>;

#[derive(Serialize)]
pub struct ConfigResponse {
    #[serde(flatten)]
    config: RingConfig,
    ring_url: String,
    cancel_url: String,
}

impl ConfigResponse {
    fn new(app: &App, caller: &Caller, config: RingConfig) -> Self {
        let (ring_url, cancel_url) = caller.ring_urls(app, &config);
        Self {
            config,
            ring_url,
            cancel_url,
        }
    }
}

#[derive(Serialize)]
pub struct RingResponse {
    status: &'static str,
    config_id: Uuid,
    message: String,
    result: Option<String>,
}

impl RingResponse {
    fn new(status: &'static str, config: &RingConfig, message: String) -> Self {
        Self {
            status,
            config_id: config.id,
            message,
            result: None,
        }
    }

    fn with(self, result: Option<impl Into<String>>) -> Json<Self> {
        Json(Self {
            result: result.map(Into::into),
            ..self
        })
    }
}

fn not_found(id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        format!("Configuration not found: {id}"),
    )
}

fn find(app: &App, id: &str) -> Result<RingConfig, ApiError> {
    app.configs.get(id).ok_or_else(|| not_found(id))
}

/// Read a JSON object. Only with the JSON content type: another website can't
/// send that without asking the browser first.
fn json_object(headers: &HeaderMap, body: &Bytes) -> Result<Map<String, Value>, ApiError> {
    let fail = |kind, msg: &str, input: Value, ctx| -> ApiError {
        vec![FieldError {
            kind,
            loc: vec!["body".into()],
            msg: msg.into(),
            input,
            ctx,
        }]
        .into()
    };
    let not_object = |input| {
        let msg = "Input should be a valid dictionary or object to extract fields from";
        fail("model_attributes_type", msg, input, None)
    };
    if body.is_empty() {
        return Err(fail("missing", "Field required", Value::Null, None));
    }
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let kind = kind
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if kind != "application/json" && !(kind.starts_with("application/") && kind.ends_with("+json"))
    {
        return Err(not_object(String::from_utf8_lossy(body).into()));
    }
    match serde_json::from_slice(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(Value::Null) => Err(fail("missing", "Field required", Value::Null, None)),
        Ok(other) => Err(not_object(other)),
        Err(e) => {
            let ctx = json!({"error": e.to_string()});
            Err(fail(
                "json_invalid",
                "JSON decode error",
                json!({}),
                Some(ctx),
            ))
        }
    }
}

pub async fn list_configs(State(app): Shared, Extension(caller): Extension<Caller>) -> Json<Value> {
    let configs = app.configs.list();
    let configs: Vec<_> = configs
        .iter()
        .map(|config| ConfigResponse::new(&app, &caller, config.clone()))
        .collect();
    Json(json!({"configs": &configs, "count": configs.len()}))
}

async fn create(
    app: Arc<App>,
    caller: &Caller,
    fields: Map<String, Value>,
) -> Result<(StatusCode, Json<ConfigResponse>), ApiError> {
    let storage = app.clone();
    let config = blocking(move || storage.configs.create(fields)).await?;
    Ok((
        StatusCode::CREATED,
        Json(ConfigResponse::new(&app, caller, config)),
    ))
}

pub async fn create_config(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<ConfigResponse>), ApiError> {
    let fields = check::config_fields(&json_object(&headers, &body)?, false)?;
    create(app, &caller, fields).await
}

pub async fn get_config(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Answer<ConfigResponse> {
    let config = find(&app, &id)?;
    Ok(Json(ConfigResponse::new(&app, &caller, config)))
}

pub async fn update_config(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer<ConfigResponse> {
    let fields = check::config_fields(&json_object(&headers, &body)?, true)?;
    let storage = app.clone();
    let config = blocking(move || {
        storage.configs.update(&id, fields).map_err(|e| match e {
            StorageError::NotFound => not_found(&id),
            e => e.into(),
        })
    })
    .await?;
    Ok(Json(ConfigResponse::new(&app, &caller, config)))
}

pub async fn delete_config(
    State(app): Shared,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let config = find(&app, &id)?;
    if let Some(call) = app.rings.get(config.id) {
        call.cancel();
    }
    blocking(move || app.configs.delete(&config.id.to_string())).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn clone_config(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<ConfigResponse>), ApiError> {
    let config = find(&app, &id)?;
    let mut copy = config.clone();
    copy.name = format!("{} (Copy)", config.name);
    copy.slug = config
        .slug
        .filter(|slug| !slug.is_empty())
        .map(|slug| format!("{slug}-copy"));
    let copy = json!(copy);
    let fields = check::config_fields(copy.as_object().expect("a config is an object"), false)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, check::message(&e)))?;
    create(app, &caller, fields).await
}

/// Start a ring and log it for this caller.
fn start(
    app: &Arc<App>,
    caller: &Caller,
    config: &RingConfig,
    seconds: f64,
    trigger_type: &str,
) -> Option<Arc<ActiveCall>> {
    let event = RingEvent {
        id: Uuid::new_v4(),
        timestamp: Time::now(),
        completed_at: None,
        config_id: config.id,
        config_name: config.name.clone(),
        config_slug: config.slug.clone(),
        duration: seconds,
        duration_actual: None,
        result: None,
        source_ip: Some(caller.ip.clone()),
        source_user: caller.user.clone(),
        trigger_type: trigger_type.into(),
    };
    app.rings.start(app, config, seconds, event)
}

fn already_ringing(config: &RingConfig) -> Json<RingResponse> {
    let message = format!("Ring already in progress for {}", config.name);
    Json(RingResponse::new("already_ringing", config, message))
}

async fn completed(
    call: &ActiveCall,
    config: &RingConfig,
    seconds: f64,
    what: &str,
) -> Json<RingResponse> {
    let result = call
        .wait(seconds + 10.0)
        .await
        .map_or("unknown", |result| result.as_str());
    let message = format!("{what} completed for {}", config.name);
    RingResponse::new("completed", config, message).with(Some(result))
}

pub async fn test_config(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    mut query: Query,
) -> Answer<RingResponse> {
    let seconds = query
        .float("duration", None)
        .unwrap_or(3.0)
        .clamp(0.0, 10.0);
    query.finish()?;
    let config = find(&app, &id)?;
    match start(&app, &caller, &config, seconds, "test") {
        Some(call) => Ok(completed(&call, &config, seconds, "Test ring").await),
        None => Ok(already_ringing(&config)),
    }
}

pub async fn trigger_ring(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    mut query: Query,
) -> Answer<RingResponse> {
    let seconds = query.float("duration", Some((0.1, 300.0)));
    let wait = query.bool("wait").unwrap_or(false);
    query.finish()?;
    let config = find(&app, &id)?;
    if !config.enabled {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Configuration is disabled",
        ));
    }
    let seconds = seconds.unwrap_or(config.ring_duration);

    if let Some(call) = app.rings.get(config.id) {
        match config.overlap_behavior {
            Overlap::Ignore => return Ok(already_ringing(&config)),
            Overlap::Extend => {
                call.extend(seconds);
                let message = format!("Ring extended for {} (duration={seconds:?}s)", config.name);
                return Ok(Json(RingResponse::new("extended", &config, message)));
            }
            Overlap::Replace => {
                call.cancel();
                call.wait(seconds + 10.0).await;
            }
        }
    }
    // None if another request was faster
    let Some(call) = start(&app, &caller, &config, seconds, "ring") else {
        return Ok(already_ringing(&config));
    };
    if wait {
        return Ok(completed(&call, &config, seconds, "Ring").await);
    }
    let message = format!("Ring started for {} (duration={seconds:?}s)", config.name);
    Ok(Json(RingResponse::new("started", &config, message)))
}

pub async fn cancel_ring(State(app): Shared, Path(id): Path<String>) -> Answer<RingResponse> {
    let config = find(&app, &id)?;
    let Some(call) = app.rings.get(config.id) else {
        let message = format!("No active ring for {}", config.name);
        return Ok(Json(RingResponse::new("not_active", &config, message)));
    };
    call.cancel();
    let message = format!("Cancelling ring for {}", config.name);
    Ok(Json(RingResponse::new("cancelling", &config, message)))
}

pub async fn ring_status(State(app): Shared, Path(id): Path<String>) -> Answer<RingResponse> {
    let config = find(&app, &id)?;
    if let Some(call) = app.rings.get(config.id) {
        let message = format!("Ring in progress for {}", config.name);
        return Ok(RingResponse::new("ringing", &config, message).with(Some(call.state())));
    }
    let message = format!("No active ring for {}", config.name);
    Ok(RingResponse::new("idle", &config, message).with(config.last_ring_status.clone()))
}

pub async fn active_rings(State(app): Shared) -> Json<Value> {
    Json(json!({"active": app.rings.active()}))
}

pub async fn list_events(State(app): Shared, mut query: Query) -> Answer<Value> {
    let config_id = query.parsed(
        "config_id",
        "uuid_parsing",
        "Input should be a valid UUID",
        |id| Uuid::parse_str(id).ok(),
    );
    let since = query.parsed(
        "since",
        "datetime_from_date_parsing",
        "Input should be a valid datetime or date",
        Time::parse,
    );
    let ago = |amount: i64, unit: i64| Time::seconds_ago(amount.saturating_mul(unit));
    let hours = query
        .int("hours", 1, i64::MAX)
        .map(|hours| ago(hours, 3600));
    let days = query
        .int("days", 1, i64::MAX)
        .map(|days| ago(days, 24 * 3600));
    let limit = query.int("limit", 1, 500).unwrap_or(50) as usize;
    let offset = query.int("offset", 0, i64::MAX).unwrap_or(0) as usize;
    query.finish()?;
    let filter = EventFilter {
        config_id,
        since: since.or(hours).or(days),
        result: query.get("result").map(str::to_owned),
        trigger_type: query.get("trigger_type").map(str::to_owned),
        limit,
        offset,
    };
    let (events, total) = blocking(move || app.events.list(&filter)).await?;
    Ok(Json(
        json!({"events": events, "count": events.len(), "total": total}),
    ))
}
