//! HTTP API, version 1. Everything lives under `/api/v1`.

mod account;
mod admin;
mod auth;
mod items;
mod server;
mod views;

use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequest, FromRequestParts};
use axum::routing::{delete, get, post};
use axum::extract::rejection::{PathRejection, QueryRejection};

use crate::AppState;
use crate::error::ApiError;

pub fn router(state: Arc<AppState>) -> Router {
    let v1 = Router::new()
        .route("/server", get(server::info))
        .route("/auth/signup", post(auth::signup))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/me", get(account::me))
        .route("/me/password", post(account::change_password))
        .route("/devices", get(account::list_devices))
        .route("/devices/{id}", delete(account::revoke_device))
        .route("/admin/users", get(admin::list_users).post(admin::create_user))
        .route("/items", get(items::list).post(items::create))
        .route("/items/{id}", get(items::get).patch(items::update).delete(items::delete))
        .route("/views/inbox", get(views::inbox))
        .route("/views/today", get(views::today))
        .route("/views/upcoming", get(views::upcoming))
        .route("/views/projects/{id}", get(views::project))
        .route("/search", get(views::search))
        .fallback(|| async { ApiError::not_found() });

    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .nest("/api/v1", v1)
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
    fn from(r: PathRejection) -> Self {
        // e.g. `/items/not-a-uuid`: nothing can live there.
        let _ = r;
        ApiError::not_found()
    }
}
