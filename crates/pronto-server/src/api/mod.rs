//! HTTP API, version 1. Everything lives under `/api/v1`.
//!
//! Routes are registered through `utoipa-axum`, so every endpoint is declared
//! once (its `#[utoipa::path]`) and the OpenAPI spec can't drift from the
//! router. The spec is served at `/api/v1/openapi.json`.

mod account;
mod admin;
mod auth;
mod checkins;
mod etag;
mod habits;
mod items;
mod lists;
mod repeating;
mod resources;
mod search;
mod server;
mod spaces;
mod sync;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts};
use axum::http::{HeaderName, HeaderValue, Request, StatusCode, header};
use axum::routing::get;
use tower::ServiceBuilder;
use tower_http::LatencyUnit;
use tower_http::compression::CompressionLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::{DefaultOnResponse, TraceLayer};
use tracing::Level;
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
        description = "Self-hostable server for tasks, events and notes, synced across devices. \
                       How to build an app on it: docs/CLIENT_GUIDE.md.\n\n\
                       Authenticate with `Authorization: Bearer <token>` (from signup or login). \
                       Errors are always `{\"error\": {\"code\", \"message\"}}`; branch on `code`."
    ),
    modifiers(&Security),
    tags(
        (name = "server", description = "What this server is"),
        (name = "auth", description = "Signup, login, logout"),
        (name = "account", description = "Your account and devices"),
        (name = "admin", description = "Server administration"),
        (name = "projects", description = "Projects: containers with an overview doc, sections and settings"),
        (name = "tasks", description = "Tasks. Today and overdue: `status=todo&to=<today>`"),
        (name = "events", description = "Events. A day's agenda: `from=<day>&to=<day>`"),
        (name = "notes", description = "Notes: documents, alone or in a project"),
        (name = "habits", description = "Habits: a schedule, daily check-ins, streaks"),
        (name = "search", description = "Full-text search across all kinds"),
        (name = "spaces", description = "Shared spaces and their members (roles: owner, editor, contributor)"),
        (name = "sync", description = "Offline-first sync: pull changes, push edits, listen for events"),
    ),
    components(schemas(ErrorBody, sync::SyncEvent, sync::CheckinFields))
)]
struct ApiDoc;

/// The bearer token scheme referenced by protected endpoints.
struct Security;

/// Search results and sync pulls mix the five kinds (`AnyItem`). Declaring
/// `kind` as the discriminator lets client generators pick the right type.
struct KindDiscriminator;

impl Modify for KindDiscriminator {
    fn modify(&self, spec: &mut Spec) {
        use utoipa::openapi::RefOr;
        use utoipa::openapi::schema::{Discriminator, Schema};
        let Some(components) = spec.components.as_mut() else { return };
        if let Some(RefOr::T(Schema::OneOf(one_of))) = components.schemas.get_mut("AnyItem") {
            one_of.discriminator = Some(Discriminator::with_mapping(
                "kind",
                ["project", "task", "event", "note", "habit"].map(|kind| {
                    let schema = format!("{}{}", kind[..1].to_uppercase(), &kind[1..]);
                    (kind, format!("#/components/schemas/{schema}"))
                }),
            ));
        }
    }
}

/// OpenAPI 3.1 requires a `description` on every response, and utoipa leaves
/// it out when the code gives none. Fill those with the status code's reason
/// phrase ("OK", "Created"), so strict client generators accept the spec.
struct ResponseDescriptions;

impl Modify for ResponseDescriptions {
    fn modify(&self, spec: &mut Spec) {
        use axum::http::StatusCode;
        use utoipa::openapi::RefOr;
        for item in spec.paths.paths.values_mut() {
            let ops = [
                &mut item.get,
                &mut item.put,
                &mut item.post,
                &mut item.delete,
                &mut item.options,
                &mut item.head,
                &mut item.patch,
                &mut item.trace,
                &mut item.query,
            ];
            for op in ops.into_iter().flatten() {
                for (status, response) in &mut op.responses.responses {
                    if let RefOr::T(response) = response
                        && response.description.is_empty()
                    {
                        let reason = status.parse::<u16>().ok().and_then(|s| StatusCode::from_u16(s).ok());
                        response.description =
                            reason.and_then(|s| s.canonical_reason()).unwrap_or("Response").to_owned();
                    }
                }
            }
        }
    }
}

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
        .routes(routes!(account::get_settings, account::update_settings))
        .routes(routes!(account::list_devices))
        .routes(routes!(account::revoke_device))
        .routes(routes!(admin::list_users, admin::create_user))
        .routes(routes!(spaces::create))
        .routes(routes!(spaces::get, spaces::update, spaces::delete))
        .routes(routes!(spaces::add_member))
        .routes(routes!(spaces::update_member, spaces::remove_member))
        .routes(routes!(lists::list_projects, items::projects::create))
        .routes(routes!(items::projects::get, items::projects::update, items::projects::delete))
        .routes(routes!(lists::list_tasks, items::tasks::create))
        .routes(routes!(repeating::occurrences))
        .routes(routes!(checkins::list_for_task))
        .routes(routes!(checkins::set_for_task, checkins::delete_for_task))
        .routes(routes!(items::tasks::get, items::tasks::update, items::tasks::delete))
        .routes(routes!(lists::list_events, items::events::create))
        .routes(routes!(items::events::get, items::events::update, items::events::delete))
        .routes(routes!(lists::list_notes, items::notes::create))
        .routes(routes!(items::notes::get, items::notes::update, items::notes::delete))
        .routes(routes!(lists::list_habits, items::habits::create))
        .routes(routes!(habits::due))
        .routes(routes!(checkins::list_for_habit))
        .routes(routes!(checkins::set_for_habit, checkins::delete_for_habit))
        .routes(routes!(habits::stats))
        .routes(routes!(items::habits::get, items::habits::update, items::habits::delete))
        .routes(routes!(search::search))
        .routes({
            // A device back from a long time offline pushes up to 500 edits,
            // with whole note bodies: allow more than axum's default 2 MB.
            let (schemas, paths, router) = routes!(sync::pull, sync::push);
            (schemas, paths, router.layer(DefaultBodyLimit::max(MAX_PUSH_BYTES)))
        })
        .routes(routes!(sync::events));
    let (router, mut spec) = OpenApiRouter::with_openapi(ApiDoc::openapi()).nest("/api/v1", v1).split_for_parts();
    // After the routes added their schemas (AnyItem comes from them).
    KindDiscriminator.modify(&mut spec);
    ResponseDescriptions.modify(&mut spec);
    spec.servers = Some(vec![Server::new("/")]);
    (router, spec)
}

/// The OpenAPI document for this server's API.
pub fn openapi() -> Spec {
    api().1
}

/// The largest sync push body. Larger pushes get 413; apps then send fewer
/// mutations per request.
pub const MAX_PUSH_BYTES: usize = 16 * 1024 * 1024;

/// How long a request may take before the server gives up on it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub fn router(state: Arc<AppState>) -> Router {
    let (api, spec) = api();
    let spec = Arc::new(spec);
    let docs =
        Router::new().route("/api/v1/openapi.json", get(move || async move { axum::Json(spec.as_ref().clone()) }));
    let app = Router::new()
        // Liveness: the process answers. Use for the platform's restart check.
        .route("/healthz", get(|| async { "ok" }))
        // Readiness: the database answers too. Use for monitoring, not for
        // restarts (a database outage must not restart Pronto in a loop).
        .route("/readyz", get(readyz))
        .merge(api)
        .merge(docs)
        .fallback(|| async { ApiError::not_found() })
        .with_state(state);
    with_http_layers(app)
}

/// `GET /readyz`: `ok` when the database answers within 2 s, else `503`.
async fn readyz(axum::extract::State(state): axum::extract::State<Arc<AppState>>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let check = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&state.db);
    match tokio::time::timeout(Duration::from_secs(2), check).await {
        Ok(Ok(_)) => "ok".into_response(),
        Ok(Err(e)) => {
            tracing::warn!("readiness check: database error: {e}");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
        }
        Err(_) => {
            tracing::warn!("readiness check: database didn't answer within 2 s");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
        }
    }
}

/// Cross-cutting HTTP behaviour, outermost first:
/// - every request gets an `x-request-id` (kept if the client sent one) that
///   is echoed back and attached to every log line of that request;
/// - one log line per request with method, path (no query string: it can hold
///   search terms), status and latency; tokens never reach the logs;
/// - requests taking longer than [`REQUEST_TIMEOUT`] get a 503;
/// - responses are gzip-compressed when the client accepts it;
/// - basic security headers, and `no-store` so tokens and personal data
///   aren't kept in shared caches.
fn with_http_layers(app: Router) -> Router {
    let request_id = HeaderName::from_static("x-request-id");
    let layers = ServiceBuilder::new()
        .layer(SetSensitiveRequestHeadersLayer::new([header::AUTHORIZATION, header::COOKIE]))
        .layer(SetRequestIdLayer::new(request_id.clone(), MakeRequestUuid))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|req: &Request<Body>| {
                    let id = req.headers().get("x-request-id").and_then(|v| v.to_str().ok()).unwrap_or("-");
                    tracing::info_span!("request", method = %req.method(), path = %req.uri().path(), request_id = %id)
                })
                .on_request(())
                .on_response(DefaultOnResponse::new().level(Level::INFO).latency_unit(LatencyUnit::Millis)),
        )
        .layer(PropagateRequestIdLayer::new(request_id))
        // Note for M7: long-lived streams (SSE) must be exempt from this.
        .layer(TimeoutLayer::with_status_code(StatusCode::SERVICE_UNAVAILABLE, REQUEST_TIMEOUT))
        .layer(CompressionLayer::new())
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")))
        .layer(SetResponseHeaderLayer::if_not_present(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")))
        .layer(SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, HeaderValue::from_static("no-store")));
    app.layer(layers)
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
