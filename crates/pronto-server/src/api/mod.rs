//! HTTP API, version 1. Everything lives under `/api/v1`.
//!
//! Routes are registered through `utoipa-axum`, so every endpoint is declared
//! once (its `#[utoipa::path]`) and the OpenAPI spec can't drift from the
//! router. The spec is served at `/api/v1/openapi.json`.

mod account;
mod admin;
mod auth;
mod items;
mod server;
mod views;

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts};
use axum::routing::get;
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
use utoipa::openapi::{OpenApi as Spec, Server};
use utoipa::{Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;
use crate::error::ApiError;
pub use crate::error::ErrorBody;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Pronto API",
        description = "Self-hostable server for tasks, events and notes. Content lives in a vault of \
                       Markdown files; see docs/VAULT_FORMAT.md.\n\n\
                       Authenticate with `Authorization: Bearer <token>` (from signup or login). \
                       Errors are always `{\"error\": {\"code\", \"message\"}}`; branch on `code`."
    ),
    modifiers(&Security),
    tags(
        (name = "server", description = "What this server is"),
        (name = "auth", description = "Signup, login, logout"),
        (name = "account", description = "Your account and devices"),
        (name = "admin", description = "Server administration"),
        (name = "items", description = "Projects, tasks, events and notes"),
        (name = "views", description = "Inbox, Today, Upcoming, project pages"),
        (name = "search", description = "Full-text search"),
    ),
    components(schemas(ErrorBody))
)]
struct ApiDoc;

/// The bearer token scheme referenced by protected endpoints.
struct Security;

impl Modify for Security {
    fn modify(&self, spec: &mut Spec) {
        let components = spec.components.get_or_insert_with(Default::default);
        components.add_security_scheme("token", SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)));
    }
}

/// All API routes, unattached to state, plus the spec they produce.
fn api() -> (Router<Arc<AppState>>, Spec) {
    let v1 = OpenApiRouter::new()
        .routes(routes!(server::info))
        .routes(routes!(auth::signup))
        .routes(routes!(auth::login))
        .routes(routes!(auth::logout))
        .routes(routes!(account::me))
        .routes(routes!(account::change_password))
        .routes(routes!(account::list_devices))
        .routes(routes!(account::revoke_device))
        .routes(routes!(admin::list_users, admin::create_user))
        .routes(routes!(items::list, items::create))
        .routes(routes!(items::get, items::update, items::delete))
        .routes(routes!(views::inbox))
        .routes(routes!(views::today))
        .routes(routes!(views::upcoming))
        .routes(routes!(views::project))
        .routes(routes!(views::search));
    let (router, mut spec) = OpenApiRouter::with_openapi(ApiDoc::openapi()).nest("/api/v1", v1).split_for_parts();
    spec.servers = Some(vec![Server::new("/")]);
    (router, spec)
}

/// The OpenAPI document for this server's API.
pub fn openapi() -> Spec {
    api().1
}

pub fn router(state: Arc<AppState>) -> Router {
    let (api, spec) = api();
    let spec = Arc::new(spec);
    let docs =
        Router::new().route("/api/v1/openapi.json", get(move || async move { axum::Json(spec.as_ref().clone()) }));
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(api)
        .merge(docs)
        .fallback(|| async { ApiError::not_found() })
        .with_state(state)
}

/// `axum::Json`, but malformed bodies produce our JSON error format.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(ApiError))]
pub struct Json<T>(pub T);

impl<T: serde::Serialize> axum::response::IntoResponse for Json<T> {
    fn into_response(self) -> axum::response::Response {
        axum::Json(self.0).into_response()
    }
}

/// `axum::extract::Query` with our JSON error format.
#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Query), rejection(ApiError))]
pub struct Query<T>(pub T);

/// `axum::extract::Path` with our JSON error format.
#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(ApiError))]
pub struct Path<T>(pub T);

impl From<QueryRejection> for ApiError {
    fn from(r: QueryRejection) -> Self {
        ApiError::bad_request("invalid_query", r.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(_: PathRejection) -> Self {
        // e.g. `/items/not-a-uuid`: nothing can live there.
        ApiError::not_found()
    }
}
