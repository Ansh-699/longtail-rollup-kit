//! The two endpoints every service exposes: `/status` (JSON, whatever the
//! service reports) and `/healthz`, which turns 503 once no post has landed
//! for [`MAX_SILENCE_S`] seconds, so a supervisor restarts a reporter that
//! stopped reaching the chain.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;

use crate::now_s;

/// `/healthz` fails after this long without a landed post.
pub const MAX_SILENCE_S: u64 = 30;

/// Healthy while the last landed post, or the start of the service when
/// none has landed yet, is at most [`MAX_SILENCE_S`] seconds ago.
pub fn healthy(now: u64, started: u64, last_landed: Option<u64>) -> bool {
    now.saturating_sub(last_landed.unwrap_or(started)) <= MAX_SILENCE_S
}

/// `status` produces the body of `/status`; `last_landed` the unix time of
/// the last post seen on chain (`ReporterStatus::last_landed_at`, or the
/// newest of several reporters).
pub fn router(
    status: impl Fn() -> Value + Send + Sync + 'static,
    last_landed: impl Fn() -> Option<u64> + Send + Sync + 'static,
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
                    if healthy(now, started, last) {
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
        // Thirty seconds of grace from the start, then from each landed post.
        assert!(healthy(started + 30, started, None));
        assert!(!healthy(started + 31, started, None));
        assert!(healthy(5_030, started, Some(5_000)));
        assert!(!healthy(5_031, started, Some(5_000)));
    }

    #[tokio::test]
    async fn the_endpoints_answer_over_http() {
        let landed = Arc::new(AtomicU64::new(0));
        let seen = landed.clone();
        let app = router(
            || json!({ "posts": 3, "stopped": null }),
            move || Some(seen.load(Ordering::SeqCst)).filter(|at| *at > 0),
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
        landed.store(now_s() - 31, Ordering::SeqCst);
        let response = http.get(format!("{url}/healthz")).send().await.unwrap();
        assert_eq!(response.status(), 503);
        assert!(response
            .text()
            .await
            .unwrap()
            .starts_with("no post landed for 3"));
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
