//! `ETag`, `If-Match` and `If-None-Match`: so clients never overwrite an edit
//! they haven't seen, and can skip downloading what they already have.

use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;

/// An etag from `If-Match` / `If-None-Match`, without quotes or `W/`.
/// `*` (any version) counts as no condition.
pub fn etag_header(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    let tag = value.strip_prefix("W/").unwrap_or(value).trim_matches('"');
    (!tag.is_empty() && tag != "*").then(|| tag.to_owned())
}

pub fn with_etag(mut response: Response, etag: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}
