//! JSON-RPC over HTTP, plus one persistent websocket that turns
//! `signatureSubscribe` into "processed" push timestamps.

use std::collections::HashMap;
use std::ops::AsyncFnOnce;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex};
use tokio_tungstenite::tungstenite::Message;

use crate::solana::{b58, Keypair, Pubkey};

/// Logs in to a private rollup's front door (MagicBlock's query filtering
/// service): asks `<door>/auth/challenge?pubkey=<key>`, signs the challenge
/// text with `key` and posts it to `<door>/auth/login`; returns the session
/// token. Every read and send of that wallet then goes to
/// `<door>/?token=<token>` ([`door_rpc`]). The same login as `login` in
/// `scripts/lib.mjs`.
pub async fn door_login(door: &str, key: &Keypair) -> Result<String> {
    door_login_with(door, &key.pubkey(), async |text| {
        Ok(key.sign_message(text.as_bytes()))
    })
    .await
}

/// Same login for a remote wallet. The signer can inspect the challenge
/// and refuse it without issuing a login request.
pub async fn door_login_with(
    door: &str,
    address: &Pubkey,
    sign: impl AsyncFnOnce(&str) -> Result<[u8; 64]>,
) -> Result<String> {
    let door = door.trim_end_matches('/');
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let me = b58(address);
    let challenge: Value = http
        .get(format!("{door}/auth/challenge"))
        .query(&[("pubkey", &me)])
        .send()
        .await
        .context("the door's challenge")?
        .json()
        .await
        .context("the door's challenge")?;
    let text = challenge["challenge"]
        .as_str()
        .ok_or_else(|| anyhow!("the door sent no challenge: {challenge}"))?;
    let signature = b58(&sign(text).await?);
    let response = http
        .post(format!("{door}/auth/login"))
        .json(&json!({"pubkey": me, "challenge": text, "signature": signature}))
        .send()
        .await
        .context("the door's login")?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    match body["token"].as_str() {
        Some(token) => Ok(token.to_string()),
        None => bail!(
            "the door refused the login: HTTP {} {body}",
            status.as_u16()
        ),
    }
}

/// The rollup as `key` sees it through a private rollup's door: an [`Rpc`]
/// on `<door>/?token=<token>`.
// ponytail: logs in once; a door that expires its tokens needs a new login
// (call this again) when it starts answering 401.
pub async fn door_rpc(door: &str, key: &Keypair) -> Result<Rpc> {
    let token = door_login(door, key).await?;
    Rpc::new(&format!("{}/?token={token}", door.trim_end_matches('/')))
}

#[derive(Clone)]
pub struct Rpc {
    http: reqwest::Client,
    url: String,
    /// Where `send_transaction` retries when `url` refuses (e.g. a public RPC's 429).
    fallback: Option<String>,
    /// Whether `send_transaction` asks the RPC to simulate first.
    preflight: bool,
}

impl Rpc {
    /// The URL calls go to.
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn new(url: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(32)
            .tcp_nodelay(true)
            .build()?;
        Ok(Self {
            http,
            url: url.to_string(),
            fallback: None,
            preflight: false,
        })
    }

    /// A sender for a ledger where a failed transaction still pays its fee
    /// (Solana itself): the RPC simulates first and refuses what would
    /// fail, so a retry loop cannot burn the payer. Leave it off for a
    /// rollup, where fees are zero and the simulation is one more round trip.
    pub fn with_preflight(mut self) -> Self {
        self.preflight = true;
        self
    }

    /// A sender that retries a refused send once on `fallback` (when it differs).
    pub fn with_fallback(mut self, fallback: &str) -> Self {
        self.fallback = (fallback != self.url).then(|| fallback.to_string());
        self
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_at(&self.url, method, params).await
    }

    /// Check the destination before starting a live price reporter. Even a
    /// failed transaction can leave its instruction data on a base ledger.
    /// This checks routing, not the validator's hardware or retention policy.
    pub async fn require_rollup(&self, validator: &Pubkey) -> Result<()> {
        if *validator == [0; 32] {
            bail!("live reference data requires a nonzero rollup validator");
        }
        if self.fallback.is_some() {
            bail!("a live reference feed cannot use a fallback RPC");
        }
        let result = self
            .call("getIdentity", json!([]))
            .await
            .map_err(|_| anyhow!("could not verify the rollup RPC identity"))?;
        if result["identity"].as_str() != Some(b58(validator).as_str()) {
            bail!("rollup RPC identity does not match the configured validator");
        }
        Ok(())
    }

    async fn call_at(&self, url: &str, method: &str, params: Value) -> Result<Value> {
        // without_url: keyed RPC URLs carry their API key in the query string; keep it out of logs.
        let body: Value = self
            .http
            .post(url)
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("{method}: request failed"))?
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("{method}: invalid response"))?;
        if let Some(error) = body.get("error") {
            bail!("{method}: {error}");
        }
        body.get("result")
            .cloned()
            .ok_or_else(|| anyhow!("{method}: no result"))
    }

    pub async fn multiple_accounts(&self, keys: &[Pubkey]) -> Result<Vec<Option<Vec<u8>>>> {
        let keys: Vec<String> = keys.iter().map(|k| b58(k)).collect();
        let result = self
            .call(
                "getMultipleAccounts",
                json!([keys, { "encoding": "base64", "commitment": "confirmed" }]),
            )
            .await?;
        result["value"]
            .as_array()
            .ok_or_else(|| anyhow!("getMultipleAccounts: no value"))?
            .iter()
            .map(|account| match account["data"][0].as_str() {
                Some(data) => Ok(Some(B64.decode(data)?)),
                None => Ok(None),
            })
            .collect()
    }

    pub async fn account(&self, key: &Pubkey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .multiple_accounts(std::slice::from_ref(key))
            .await?
            .pop()
            .flatten())
    }

    /// One account at "processed": includes transactions whose push we just saw.
    pub async fn account_processed(&self, key: &Pubkey) -> Result<Option<Vec<u8>>> {
        let result = self
            .call(
                "getAccountInfo",
                json!([b58(key), { "encoding": "base64", "commitment": "processed" }]),
            )
            .await?;
        match result["value"]["data"][0].as_str() {
            Some(data) => Ok(Some(B64.decode(data)?)),
            None => Ok(None),
        }
    }

    pub async fn latest_blockhash(&self) -> Result<[u8; 32]> {
        let result = self
            .call("getLatestBlockhash", json!([{ "commitment": "confirmed" }]))
            .await?;
        let text = result["value"]["blockhash"]
            .as_str()
            .ok_or_else(|| anyhow!("getLatestBlockhash: no blockhash"))?;
        crate::solana::pubkey(text)
    }

    pub async fn send_transaction(&self, wire: &[u8]) -> Result<String> {
        let params = if self.preflight {
            json!([B64.encode(wire), { "encoding": "base64", "skipPreflight": false, "preflightCommitment": "confirmed", "maxRetries": 0 }])
        } else {
            json!([B64.encode(wire), { "encoding": "base64", "skipPreflight": true, "maxRetries": 0 }])
        };
        let result = match (
            self.call("sendTransaction", params.clone()).await,
            &self.fallback,
        ) {
            (Err(_), Some(fallback)) => self.call_at(fallback, "sendTransaction", params).await?,
            (result, _) => result?,
        };
        result
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("sendTransaction: no signature"))
    }

    /// Polls until the rollup reports `signature` processed: Some((ok, slot)) or None on timeout.
    pub async fn poll_processed(&self, signature: &str, limit: Duration) -> Option<(bool, u64)> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Ok(result) = self
                .call("getSignatureStatuses", json!([[signature]]))
                .await
            {
                let status = &result["value"][0];
                if !status.is_null() {
                    return Some((
                        status["err"].is_null(),
                        status["slot"].as_u64().unwrap_or(0),
                    ));
                }
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        None
    }

    /// Plain network round trip to the RPC node.
    pub async fn ping(&self) -> Result<u64> {
        let started = Instant::now();
        self.call("getHealth", json!([])).await?;
        Ok(started.elapsed().as_millis() as u64)
    }
}

/// (arrival, succeeded, slot)
type Waiters = Arc<Mutex<HashMap<u64, oneshot::Sender<(Instant, bool, u64)>>>>;
type Acks = Arc<Mutex<HashMap<u64, oneshot::Sender<u64>>>>;
type Sink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Message,
>;

/// Subscribe before sending; the "processed" push stops the clock. That is
/// one network round trip plus the rollup's execution -- no polling.
pub struct SignatureSocket {
    sink: Mutex<Sink>,
    acks: Acks,
    waiters: Waiters,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    // The reader owns the socket's read half; without aborting it on drop the
    // TCP connection outlived every short-lived socket (the keeper opens one per
    // step) and leaked until the process hit its open-file limit.
    reader: tokio::task::AbortHandle,
}

impl Drop for SignatureSocket {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl SignatureSocket {
    pub async fn connect(rpc_url: &str) -> Result<Arc<Self>> {
        let ws_url = rpc_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        // TCP_NODELAY: back-to-back subscribe frames otherwise wait ~40 ms for the
        // server's delayed ACK (Nagle), which held every "processed" push that long.
        let (stream, _) = tokio_tungstenite::connect_async_with_config(ws_url.as_str(), None, true)
            .await
            .context("rollup websocket")?;
        let (sink, mut source) = stream.split();
        let acks: Acks = Arc::default();
        let waiters: Waiters = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let task_alive = alive.clone();
        let (task_acks, task_waiters) = (acks.clone(), waiters.clone());
        let reader = tokio::spawn(async move {
            let (acks, waiters, alive) = (task_acks, task_waiters, task_alive);
            while let Some(Ok(message)) = source.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let arrived = Instant::now();
                let Ok(body) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let (Some(id), Some(subscription)) =
                    (body["id"].as_u64(), body["result"].as_u64())
                {
                    if let Some(ack) = acks.lock().await.remove(&id) {
                        let _ = ack.send(subscription);
                    }
                } else if body["method"] == "signatureNotification" {
                    let subscription = body["params"]["subscription"].as_u64().unwrap_or(u64::MAX);
                    let ok = body["params"]["result"]["value"]["err"].is_null();
                    let slot = body["params"]["result"]["context"]["slot"]
                        .as_u64()
                        .unwrap_or(0);
                    if let Some(waiter) = waiters.lock().await.remove(&subscription) {
                        let _ = waiter.send((arrived, ok, slot));
                    }
                }
            }
            alive.store(false, Ordering::SeqCst);
        });
        Ok(Arc::new(Self {
            sink: Mutex::new(sink),
            acks,
            waiters,
            next_id: AtomicU64::new(1),
            alive,
            reader: reader.abort_handle(),
        }))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Resolves once subscribed; `processed` then waits for the push (or `None` after `limit`).
    pub async fn watch(&self, signature: &str) -> Result<Watch<'_>> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (ack_tx, ack_rx) = oneshot::channel();
        self.acks.lock().await.insert(id, ack_tx);
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": "signatureSubscribe", "params": [signature, { "commitment": "processed" }] });
        self.sink
            .lock()
            .await
            .send(Message::Text(request.to_string().into()))
            .await?;
        let subscription = tokio::time::timeout(Duration::from_secs(2), ack_rx)
            .await
            .map_err(|_| anyhow!("signatureSubscribe was not acknowledged"))??;
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(subscription, tx);
        Ok(Watch {
            socket: self,
            subscription,
            rx,
        })
    }
}

pub struct Watch<'a> {
    socket: &'a SignatureSocket,
    subscription: u64,
    rx: oneshot::Receiver<(Instant, bool, u64)>,
}

impl Watch<'_> {
    pub async fn processed(self, limit: Duration) -> Option<(Instant, bool, u64)> {
        match tokio::time::timeout(limit, self.rx).await {
            Ok(Ok(result)) => Some(result),
            _ => {
                self.socket.waiters.lock().await.remove(&self.subscription);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JSON-RPC endpoint that answers every call with `reply`.
    async fn rpc_server(reply: Value) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(move || async move { axum::Json(reply) }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    #[tokio::test]
    async fn live_references_require_one_matching_rollup() {
        let validator = [7; 32];
        let url = rpc_server(json!({"result": {"identity": b58(&validator)}})).await;
        let rpc = Rpc::new(&url).unwrap();
        rpc.require_rollup(&validator).await.unwrap();
        assert!(rpc.require_rollup(&[8; 32]).await.is_err());
        assert!(rpc
            .with_fallback("http://127.0.0.1:1")
            .require_rollup(&validator)
            .await
            .is_err());
        for response in [json!({"result": {}}), json!({"error": "private token"})] {
            let rpc = Rpc::new(&rpc_server(response).await).unwrap();
            let error = rpc.require_rollup(&validator).await.unwrap_err();
            assert!(!format!("{error:#}").contains("private token"));
        }
        let local = rpc_server(json!({"result": {"identity": b58(&[0; 32])}})).await;
        assert!(Rpc::new(&local)
            .unwrap()
            .require_rollup(&[0; 32])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn refused_send_retries_on_the_fallback() {
        let refused = rpc_server(json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": 429, "message": "Connection rate limits exceeded" } })).await;
        let keyed = rpc_server(json!({ "jsonrpc": "2.0", "id": 1, "result": "sig" })).await;
        assert!(Rpc::new(&refused)
            .unwrap()
            .send_transaction(&[1])
            .await
            .is_err());
        assert_eq!(
            Rpc::new(&refused)
                .unwrap()
                .with_fallback(&keyed)
                .send_transaction(&[1])
                .await
                .unwrap(),
            "sig"
        );
    }

    /// Answers "sig" and remembers the options of the last `sendTransaction`.
    async fn recording_server() -> (String, std::sync::Arc<std::sync::Mutex<Value>>) {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Value::Null));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let record = seen.clone();
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let record = record.clone();
                async move {
                    *record.lock().unwrap() = body["params"][1].clone();
                    axum::Json(json!({ "jsonrpc": "2.0", "id": 1, "result": "sig" }))
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    #[tokio::test]
    async fn a_send_is_simulated_first_only_where_failures_cost_a_fee() {
        let (url, seen) = recording_server().await;
        Rpc::new(&url)
            .unwrap()
            .send_transaction(&[1])
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap()["skipPreflight"], json!(true));
        Rpc::new(&url)
            .unwrap()
            .with_preflight()
            .send_transaction(&[1])
            .await
            .unwrap();
        let options = seen.lock().unwrap().clone();
        assert_eq!(options["skipPreflight"], json!(false));
        assert_eq!(options["preflightCommitment"], json!("confirmed"));
        assert_eq!(options["maxRetries"], json!(0));
    }

    #[tokio::test]
    async fn errors_do_not_leak_the_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/?api-key=SECRET", listener.local_addr().unwrap());
        drop(listener); // nothing listens: the request fails
        let error = Rpc::new(&url)
            .unwrap()
            .call("getHealth", json!([]))
            .await
            .unwrap_err();
        assert!(!format!("{error:#}").contains("SECRET"), "{error:#}");
    }

    /// Dropping a socket must close its connection (the fd leak of Oct 2026).
    #[tokio::test]
    async fn dropped_socket_closes_its_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            // Ends (None or Err) only once the client side has gone away.
            while let Some(Ok(_)) = ws.next().await {}
        });
        let socket = SignatureSocket::connect(&url).await.unwrap();
        drop(socket);
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("connection still open after drop")
            .unwrap();
    }
}
