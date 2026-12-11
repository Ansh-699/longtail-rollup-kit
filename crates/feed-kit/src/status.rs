//! The two endpoints every service exposes: `/status` (JSON, whatever the
//! service reports) and `/healthz`, which turns 503 once no post has landed
//! for the service's maximum silence, so a supervisor restarts a reporter
//! that stopped reaching the chain. The silence is the service's to choose:
//! at least twice the longest gap its reporter leaves between posts (a
//! reporter that posts every 60 s when nothing moves flapped under the 30 s
//! this module once fixed, Depthmark).

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;

use crate::now_s;

/// Healthy while the last landed post, or the start of the service when
/// none has landed yet, is at most `max_silence_s` seconds ago.
pub fn healthy(now: u64, started: u64, last_landed: Option<u64>, max_silence_s: u64) -> bool {
    now.saturating_sub(last_landed.unwrap_or(started)) <= max_silence_s
}

/// `status` produces the body of `/status`; `last_landed` the unix time of
/// the last post seen on chain (`ReporterStatus::last_landed_at`, or the
/// newest of several reporters); `/healthz` answers 503 after
/// `max_silence_s` seconds without one. Add a service's own routes with
/// `merge` or `nest`.
pub fn router(
    status: impl Fn() -> Value + Send + Sync + 'static,
    last_landed: impl Fn() -> Option<u64> + Send + Sync + 'static,
    max_silence_s: u64,
) -> Router {
    let started = now_s();
    // Handlers must be `Clone`; the closures need not be.
    let (status, last_landed) = (Arc::new(status), Arc::new(last_landed));
    Router::new()
        .route(
            "/status",
            get(move || {
                let status = status.clone();
                async move { Json(status()) }
            }),
        )
        .route(
            "/healthz",
            get(move || {
                let last = last_landed();
                async move {
                    let now = now_s();
                    if healthy(now, started, last, max_silence_s) {
                        (StatusCode::OK, "ok".to_string())
                    } else {
                        let silent = now.saturating_sub(last.unwrap_or(started));
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            format!("no post landed for {silent} s"),
                        )
                    }
                }
            }),
        )
}

/// Serves `router` on `address` until the process ends.
pub async fn serve(address: SocketAddr, router: Router) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    #[test]
    fn health_follows_the_last_landed_post() {
        let started = 1_000;
        // The silence allowed counts from the start, then from each post.
        assert!(healthy(started + 30, started, None, 30));
        assert!(!healthy(started + 31, started, None, 30));
        assert!(healthy(5_030, started, Some(5_000), 30));
        assert!(!healthy(5_031, started, Some(5_000), 30));
        // A reporter that posts every 60 s is healthy at 59 s with 120.
        assert!(healthy(5_059, started, Some(5_000), 120));
        assert!(!healthy(5_121, started, Some(5_000), 120));
    }

    #[tokio::test]
    async fn the_endpoints_answer_over_http() {
        let landed = Arc::new(AtomicU64::new(0));
        let seen = landed.clone();
        let app = router(
            || json!({ "posts": 3, "stopped": null }),
            move || Some(seen.load(Ordering::SeqCst)).filter(|at| *at > 0),
            120,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();

        let status: Value = http
            .get(format!("{url}/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status, json!({ "posts": 3, "stopped": null }));

        // Just started: healthy. A post that landed long ago: not.
        assert_eq!(
            http.get(format!("{url}/healthz"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        // A post 61 s ago is within the 120 s this service allows (a 60 s
        // reporter), one 121 s ago is not.
        landed.store(now_s() - 61, Ordering::SeqCst);
        let response = http.get(format!("{url}/healthz")).send().await.unwrap();
        assert_eq!(response.status(), 200);
        landed.store(now_s() - 121, Ordering::SeqCst);
        let response = http.get(format!("{url}/healthz")).send().await.unwrap();
        assert_eq!(response.status(), 503);
        assert!(response
            .text()
            .await
            .unwrap()
            .starts_with("no post landed for 12"));
        landed.store(now_s(), Ordering::SeqCst);
        assert_eq!(
            http.get(format!("{url}/healthz"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
}
