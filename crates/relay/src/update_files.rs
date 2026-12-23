//! The helper's update: exactly two files for Windows and two for Linux, from
//! the folder the owner puts them in. No name from a request ever reaches the file system.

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

/// (Path, file, whether it is a manifest). Helpers for Windows know the first
/// two only.
const FILES: [(&str, &str, bool); 4] = [
    ("/v1/update/manifest", "manifest.json", true),
    ("/v1/update/helper.exe", "helper.exe", false),
    ("/v1/update/manifest-linux.json", "manifest-linux.json", true),
    ("/v1/update/helper-linux-amd64", "helper-linux-amd64", false),
];

pub(crate) fn routes(mut r: Router<Arc<Server>>, dir: &Path) -> Router<Arc<Server>> {
    for (path, file, is_manifest) in FILES {
        let file = dir.join(file);
        let handler = move |req: Request| async move {
            if !is_manifest {
                return serve(&file, "application/octet-stream", req).await;
            }
            let mut r = serve(&file, "application/json", req).await;
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            r
        };
        r = r.route(path, get(handler));
    }
    r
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
