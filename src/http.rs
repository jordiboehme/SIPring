//! Routes, access rules and what all handlers share.

mod api;
mod caller;

use std::convert::Infallible;
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header, request::Parts};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tracing::{debug, error, info};

pub use caller::Caller;

use crate::check::{Checker, FieldError};
use crate::storage::StorageError;
use crate::{App, pages};

/// An error answer in the format `{"detail": ...}`.
pub struct ApiError {
    status: StatusCode,
    detail: Value,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    pub fn internal(error: &dyn fmt::Display) -> Self {
        error!("Request failed: {error}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(json!({"detail": self.detail}))).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            let basic = HeaderValue::from_static("Basic");
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, basic);
        }
        response
    }
}

impl From<Vec<FieldError>> for ApiError {
    fn from(errors: Vec<FieldError>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, json!(errors))
    }
}

impl From<StorageError> for ApiError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::NotFound => Self::new(StatusCode::NOT_FOUND, error.to_string()),
            StorageError::Refused(reason) => Self::new(StatusCode::BAD_REQUEST, reason),
            StorageError::Io(_) => Self::internal(&error),
        }
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        Self::internal(&error)
    }
}

/// Run file access outside of the async threads.
pub async fn blocking<T: Send + 'static, E: Into<ApiError> + Send + 'static>(
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, ApiError> {
    let result = tokio::task::spawn_blocking(work).await;
    result
        .map_err(|e| ApiError::internal(&e))?
        .map_err(Into::into)
}

/// Query parameters. Reading a wrong value adds an error for `finish`.
pub struct Query {
    values: Vec<(String, String)>,
    check: Checker,
}

impl<S: Sync> FromRequestParts<S> for Query {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let query = parts.uri.query().unwrap_or_default();
        let values = serde_urlencoded::from_str(query).unwrap_or_default();
        Ok(Self {
            values,
            check: Checker::new("query"),
        })
    }
}

impl Query {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn int(&mut self, name: &str, min: i64, max: i64) -> Option<i64> {
        let value = Value::from(self.get(name)?);
        self.check.int(name, &value, min, max)
    }

    pub fn float(&mut self, name: &str, range: Option<(f64, f64)>) -> Option<f64> {
        let value = Value::from(self.get(name)?);
        self.check.float(name, &value, range)
    }

    pub fn bool(&mut self, name: &str) -> Option<bool> {
        let value = Value::from(self.get(name)?);
        self.check.bool(name, &value)
    }

    pub fn parsed<T>(
        &mut self,
        name: &str,
        kind: &'static str,
        msg: &str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        let value = self.get(name)?.to_owned();
        parse(&value).or_else(|| self.check.fail(name, &value.into(), kind, msg, None))
    }

    pub fn finish(&mut self) -> Result<(), ApiError> {
        let errors = std::mem::take(&mut self.check.errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.into())
        }
    }
}

pub fn router(app: Arc<App>) -> Router {
    let protected = Router::new()
        .route("/", get(pages::dashboard))
        .route("/events", get(pages::events))
        .route("/about", get(pages::about))
        .route("/config/new", get(pages::new_config))
        .route("/config/{id}", get(pages::config_detail))
        .route("/config/{id}/edit", get(pages::edit_config))
        .route("/api/active-rings", get(api::active_rings))
        .route("/api/events", get(api::list_events))
        .route(
            "/api/configs",
            get(api::list_configs).post(api::create_config),
        )
        .route(
            "/api/configs/{id}",
            get(api::get_config)
                .put(api::update_config)
                .delete(api::delete_config),
        )
        .route("/api/configs/{id}/clone", post(api::clone_config))
        .route("/api/configs/{id}/test", post(api::test_config))
        .route_layer(from_fn_with_state(app.clone(), require_auth));
    // Simple devices like a doorbell button can't log in, so /ring stays open
    Router::new()
        .route("/ring/{id}", get(api::trigger_ring))
        .route("/ring/{id}/cancel", get(api::cancel_ring))
        .route("/ring/{id}/status", get(api::ring_status))
        .route("/health", get(async || Json(json!({"status": "healthy"}))))
        .route("/docs", get(pages::docs))
        .route("/redoc", get(pages::redoc))
        .route("/openapi.json", get(pages::openapi))
        .route("/static/{*path}", get(pages::static_file))
        .merge(protected)
        .fallback(not_found)
        .method_not_allowed_fallback(async || method_not_allowed())
        .layer(from_fn(refuse_head))
        .layer(from_fn_with_state(app.clone(), identify))
        .with_state(app)
}

fn method_not_allowed() -> ApiError {
    ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
}

/// The router answers HEAD like GET. A link preview must not ring the phone.
async fn refuse_head(request: Request, next: Next) -> Response {
    if request.method() == Method::HEAD && !request.uri().path().starts_with("/static/") {
        return ([(header::ALLOW, "GET")], method_not_allowed()).into_response();
    }
    next.run(request).await
}

/// Find out who calls, and log the request.
async fn identify(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut request: Request,
    next: Next,
) -> Response {
    let caller = Caller::new(&app.settings, peer, request.headers());
    let line = format!("{} - {} {}", caller.ip, request.method(), request.uri());
    let is_health = request.uri().path() == "/health";
    request.extensions_mut().insert(caller);
    let response = next.run(request).await;
    if is_health {
        debug!("{line} {}", response.status().as_u16());
    } else {
        info!("{line} {}", response.status().as_u16());
    }
    response
}

async fn require_auth(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if caller::is_allowed(&app.settings, request.headers()) {
        return next.run(request).await;
    }
    ApiError::new(StatusCode::UNAUTHORIZED, "Invalid credentials").into_response()
}

/// Unknown path. One slash too many at the end leads to the path without it.
async fn not_found(axum::Extension(caller): axum::Extension<Caller>, uri: Uri) -> Response {
    let path = uri.path().trim_end_matches('/');
    if path.is_empty() || path.len() == uri.path().len() {
        return ApiError::new(StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    let query = uri
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let location = format!("{}{path}{query}", caller.origin);
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response()
}
