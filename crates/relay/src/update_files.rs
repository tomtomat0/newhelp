//! The helper's update: exactly two files from the folder the owner puts them
//! in. No name from a request ever reaches the file system.

use crate::server::{not_found, Server};
use axum::{
    extract::Request,
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::{path::Path, sync::Arc};
use tower_http::services::ServeFile;

pub(crate) fn routes(r: Router<Arc<Server>>, dir: &Path) -> Router<Arc<Server>> {
    let (manifest, exe) = (dir.join("manifest.json"), dir.join("helper.exe"));
    r.route(
        "/v1/update/manifest",
        get(move |req: Request| async move {
            let mut r = serve(&manifest, "application/json", req).await;
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            r
        }),
    )
    .route(
        "/v1/update/helper.exe",
        get(move |req: Request| async move { serve(&exe, "application/octet-stream", req).await }),
    )
}

/// Serves `path`, opened anew for each request so the owner can replace it
/// without a restart.
async fn serve(path: &Path, content_type: &'static str, req: Request) -> Response {
    if !tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file()) {
        return not_found();
    }
    let Ok(r) = ServeFile::new(path).try_call(req).await else { return not_found() };
    let mut r = r.into_response();
    if let Some(t) = r.headers_mut().get_mut(header::CONTENT_TYPE) {
        *t = HeaderValue::from_static(content_type);
    }
    r
}
