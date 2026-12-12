//! The private rollup's front door from Rust: `rpc::door_login` and
//! `door_rpc` against a mock door that checks the signature, and (ignored)
//! against MagicBlock's own door on a local private rollup:
//!
//! ```text
//! LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh -- cargo test -p feed-kit --test door -- --ignored
//! ```

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Query, RawQuery},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use feed_kit::rpc::{door_login, door_login_with, door_rpc};
use feed_kit::solana::{b58, pubkey, Keypair};
use serde_json::{json, Value};

const CHALLENGE: &str = "sign me 4f2a";

/// A door that hands out `CHALLENGE`, accepts only its signature by the
/// wallet that asked, and answers JSON-RPC calls, keeping their query.
async fn mock_door() -> (String, Arc<Mutex<Vec<String>>>) {
    let queries = Arc::new(Mutex::new(vec![]));
    let seen = queries.clone();
    let app = Router::new()
        .route(
            "/auth/challenge",
            get(|Query(q): Query<Value>| async move {
                Json(json!({ "challenge": CHALLENGE, "for": q["pubkey"] }))
            }),
        )
        .route(
            "/auth/login",
            post(|Json(body): Json<Value>| async move {
                let check = || -> Option<()> {
                    let key = pubkey(body["pubkey"].as_str()?).ok()?;
                    let signature: [u8; 64] = bs58::decode(body["signature"].as_str()?)
                        .into_vec()
                        .ok()?
                        .try_into()
                        .ok()?;
                    let verifying = VerifyingKey::from_bytes(&key).ok()?;
                    (body["challenge"] == CHALLENGE).then_some(())?;
                    verifying
                        .verify(CHALLENGE.as_bytes(), &Signature::from_bytes(&signature))
                        .ok()
                };
                match check() {
                    Some(()) => (StatusCode::OK, Json(json!({ "token": "tok-1" }))),
                    None => (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({ "error": "bad signature" })),
                    ),
                }
            }),
        )
        .route(
            "/",
            post(move |RawQuery(query): RawQuery| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(query.unwrap_or_default());
                    Json(json!({ "jsonrpc": "2.0", "id": 1, "result": "ok" }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, queries)
}

#[tokio::test]
async fn a_wallet_logs_in_by_signing_the_challenge_and_reads_with_its_token() {
    let (door, queries) = mock_door().await;
    let key = Keypair::from_seed(&[5; 32]);
    assert_eq!(
        door_login(&format!("{door}/"), &key).await.unwrap(),
        "tok-1"
    );
    let rpc = door_rpc(&door, &key).await.unwrap();
    assert_eq!(rpc.url(), format!("{door}/?token=tok-1"));
    assert_eq!(rpc.call("getHealth", json!([])).await.unwrap(), "ok");
    assert_eq!(queries.lock().unwrap().as_slice(), ["token=tok-1"]);
}

#[tokio::test]
async fn a_remote_signer_can_accept_or_refuse_the_challenge() {
    let (door, _) = mock_door().await;
    let key = Keypair::from_seed(&[5; 32]);
    let token = door_login_with(&door, &key.pubkey(), async |text| {
        assert_eq!(text, CHALLENGE);
        Ok(key.sign_message(text.as_bytes()))
    })
    .await
    .unwrap();
    assert_eq!(token, "tok-1");
    let error = door_login_with(&door, &key.pubkey(), async |_| anyhow::bail!("refused"))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "refused");
}

#[tokio::test]
async fn a_refused_login_says_so() {
    let (door, _) = mock_door().await;
    // Another server's challenge: the door refuses what this one signs.
    let refusing = Router::new()
        .route(
            "/auth/challenge",
            get(|| async { Json(json!({ "challenge": "other" })) }),
        )
        .route(
            "/auth/login",
            post(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "bad signature" })),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, refusing).await.unwrap() });
    let key = Keypair::from_seed(&[5; 32]);
    let error = door_login(&other, &key).await.unwrap_err().to_string();
    assert_eq!(
        error,
        r#"the door refused the login: HTTP 401 {"error":"bad signature"}"#
    );
    // No challenge at all.
    let error = door_login(&format!("{door}/nowhere"), &key)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").starts_with("the door's challenge"),
        "{error:#}"
    );
}

/// MagicBlock's query filtering service (0.1.3) on a local private rollup:
/// a fresh wallet logs in and reads through the door.
#[tokio::test]
#[ignore = "needs LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh"]
async fn the_local_private_rollups_door_takes_the_login() {
    let door = std::env::var("DOOR_URL").unwrap_or_else(|_| "http://127.0.0.1:6699".to_string());
    let key = Keypair::from_seed(&rand_seed());
    let rpc = door_rpc(&door, &key).await.expect("login at the door");
    assert!(rpc.url().contains("/?token="));
    let slot = rpc
        .call("getSlot", json!([]))
        .await
        .expect("a read through the door");
    assert!(slot.as_u64().is_some(), "{slot}");
    println!(
        "logged in at {door} as {}; the rollup is at slot {slot}",
        b58(&key.pubkey())
    );
}

fn rand_seed() -> [u8; 32] {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut seed = [7u8; 32];
    seed[..16].copy_from_slice(&nanos.to_le_bytes());
    seed
}
