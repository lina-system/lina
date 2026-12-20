//! The web app build under `/app/`. The bundle is public code, so these routes sit outside the token and CORS layers.

use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use axum::{
    Router,
    extract::{Path as Tail, State},
    http::{StatusCode, header},
    response::{IntoResponse as _, Response},
    routing::get,
};

pub fn routes(folder: PathBuf) -> Router {
    Router::new()
        .route("/app/", get(index))
        .route("/app/{*file}", get(file))
        .with_state(folder.into())
}

async fn index(State(folder): State<Arc<Path>>) -> Response {
    read(&folder, Path::new("index.html")).await
}

async fn file(State(folder): State<Arc<Path>>, Tail(file): Tail<String>) -> Response {
    read(&folder, Path::new(&file)).await
}

async fn read(folder: &Path, file: &Path) -> Response {
    // Only plain names stay inside the folder: `..` climbs out of it and a leading `/` replaces it in `join`.
    if !file.components().all(|c| matches!(c, Component::Normal(_))) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = folder.join(file);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // `no-cache` makes the browser revalidate each file, so an upgraded server never shows a stale bundle.
    (
        [
            (header::CONTENT_TYPE, content_type(&path)),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes,
    )
        .into_response()
}

/// What the build ships. `sw.js` is JavaScript, so a browser accepts it as a service worker with scope `/app/`.
fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
