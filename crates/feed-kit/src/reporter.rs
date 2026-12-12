//! The reporter loop, generalised from the Equinox market maker: read the
//! on-chain [`Slot`], ask the source for a [`Reading`], and post when the
//! slot is due or the value moved. It posts nothing while the source is
//! degraded or stale, so old data never gets a fresh publish time, and it
//! reports why in its status.
//!
//! The product supplies two closures: `compute`, which produces the reading
//! (from CoinGecko, through [`crate::client`]), and `encode`, which turns a
//! [`Post`] into the program's own post instruction.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use rollup_kit::reference::{Caps, Slot};

use crate::now_s;
use crate::reference::{decide, index_target, landed, Post, PostPolicy, Reading};
use crate::rpc::Rpc;
use crate::solana::{b58, sign_transaction, Instruction, Keypair, Pubkey};

#[derive(Clone, Debug)]
pub struct ReporterConfig {
    /// `POST_WHEN_AGE_S`: post when the on-chain value is this old.
    pub post_when_age_s: u64,
    /// `POST_WHEN_MOVED_BPS`: ...or when the target moved more than this.
    pub post_when_moved_bps: u64,
    /// `SOURCE_MAX_AGE_S`: refuse a reading whose data is older than this.
    pub source_max_age_s: u64,
    /// Value atoms per unit of the source's value (`1e5` posts five
    /// decimals). Pick it large: the program's move cap is in bps of an
    /// integer, so a value of a few atoms can never move.
    pub scale: f64,
    /// The caps the program checks posts with.
    pub caps: Caps,
}

impl ReporterConfig {
    /// Defaults (4 s, 20 bps, 600 s) overridden by `POST_WHEN_AGE_S`,
    /// `POST_WHEN_MOVED_BPS` and `SOURCE_MAX_AGE_S`.
    pub fn from_env(scale: f64, caps: Caps) -> Result<Self> {
        let read = |name: &str, default: u64| -> Result<u64> {
            match std::env::var(name) {
                Ok(text) if text.trim().is_empty() => Ok(default),
                Ok(text) => text
                    .trim()
                    .parse()
                    .map_err(|_| anyhow!("{name} must be a whole number, not {text:?}")),
                Err(_) => Ok(default),
            }
        };
        Ok(Self {
            post_when_age_s: read("POST_WHEN_AGE_S", 4)?,
            post_when_moved_bps: read("POST_WHEN_MOVED_BPS", 20)?,
            source_max_age_s: read("SOURCE_MAX_AGE_S", 600)?,
            scale,
            caps,
        })
    }

    fn policy(&self) -> PostPolicy {
        PostPolicy {
            when_age_s: self.post_when_age_s,
            when_moved_bps: self.post_when_moved_bps,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReporterStatus {
    /// The reporter's address.
    pub key: String,
    /// When the source's data is from, unix seconds, and how old that is.
    pub source_as_of: Option<u64>,
    pub source_age_s: Option<u64>,
    /// Why nothing is being posted right now (degraded, stale or
    /// unreachable source); `None` while posting.
    pub stopped: Option<String>,
    /// Age of the value on chain when last read.
    pub onchain_age_s: Option<u64>,
    /// What the source says the value should be, in the source's unit;
    /// posts walk toward it under the program's move cap.
    pub target: Option<f64>,
    /// The last value posted, in the source's unit.
    pub last_value: Option<f64>,
    /// When the last post was sent (an attempt), unix seconds.
    pub last_posted_at: Option<u64>,
    pub posts: u64,
    /// When a post was last seen on chain, and its signature.
    pub last_landed_at: Option<u64>,
    pub last_landed_signature: Option<String>,
    pub landed_posts: u64,
    pub errors: u64,
    pub last_error: Option<String>,
}

/// What a reporter carries from one pass to the next.
#[derive(Default)]
pub struct Passes {
    /// Publish time and signature of the last post not yet seen on chain.
    pending: Option<(i64, String)>,
    blockhash: Option<(Instant, [u8; 32])>,
}

pub struct Reporter {
    /// Where the slot lives (the rollup).
    chain: Rpc,
    /// Where posts are sent; may be the same endpoint.
    sender: Rpc,
    key: Keypair,
    /// The account that embeds the slot, and the slot's byte offset in it.
    account: Pubkey,
    offset: usize,
    config: ReporterConfig,
    status: Arc<Mutex<ReporterStatus>>,
}

impl Reporter {
    pub fn new(
        chain_url: &str,
        send_url: &str,
        key: Keypair,
        account: Pubkey,
        offset: usize,
        config: ReporterConfig,
    ) -> Result<Self> {
        let status = ReporterStatus {
            key: b58(&key.pubkey()),
            ..ReporterStatus::default()
        };
        Ok(Self {
            chain: Rpc::new(chain_url)?,
            sender: Rpc::new(send_url)?.with_fallback(chain_url),
            key,
            account,
            offset,
            config,
            status: Arc::new(Mutex::new(status)),
        })
    }

    /// Shared with the status endpoint.
    pub fn status(&self) -> Arc<Mutex<ReporterStatus>> {
        self.status.clone()
    }

    fn update(&self, change: impl FnOnce(&mut ReporterStatus)) {
        change(&mut self.status.lock().expect("status lock"));
    }

    async fn read_slot(&self) -> Result<Slot> {
        let data = self
            .chain
            .account(&self.account)
            .await?
            .ok_or_else(|| anyhow!("slot account {} is missing", b58(&self.account)))?;
        let bytes = data.get(self.offset..self.offset + 32).ok_or_else(|| {
            anyhow!(
                "slot account is {} bytes, no slot at {}",
                data.len(),
                self.offset
            )
        })?;
        let word = |at: usize| -> [u8; 8] { bytes[at..at + 8].try_into().expect("eight bytes") };
        Ok(Slot {
            value: i64::from_le_bytes(word(0)),
            confidence: u64::from_le_bytes(word(8)),
            publish_time: i64::from_le_bytes(word(16)),
            sequence: u64::from_le_bytes(word(24)),
        })
    }

    /// One pass. `Ok(Some(post))` when a post was sent, `Ok(None)` when
    /// none was due, `Err` when the chain or the source could not be used
    /// (the status says which).
    pub async fn step<C, F, E>(
        &self,
        passes: &mut Passes,
        compute: &C,
        encode: &E,
    ) -> Result<Option<Post>>
    where
        C: Fn() -> F,
        F: Future<Output = Result<Reading>>,
        E: Fn(&Post) -> Instruction,
    {
        // The chain first: it tells whether the last post landed, even when
        // the source is down.
        let slot = self.read_slot().await?;
        let now = now_s();
        let landed_signature = if landed(
            passes.pending.as_ref().map(|(publish, _)| *publish),
            slot.publish_time,
        ) {
            passes.pending.take().map(|(_, signature)| signature)
        } else {
            None
        };
        self.update(|status| {
            status.onchain_age_s = Some(now.saturating_sub(slot.publish_time.max(0) as u64));
            if let Some(signature) = landed_signature {
                status.landed_posts += 1;
                status.last_landed_at = Some(now);
                status.last_landed_signature = Some(signature);
            }
        });

        let reading = match compute().await {
            Ok(reading) => reading,
            Err(error) => {
                self.update(|status| {
                    status.stopped = Some(format!("source unreachable: {error:#}"))
                });
                return Err(error.context("source"));
            }
        };
        self.update(|status| {
            status.source_as_of = reading.as_of;
            status.source_age_s = reading.as_of.map(|as_of| now.saturating_sub(as_of));
        });
        let (value, confidence) = match index_target(&reading, now, self.config.source_max_age_s) {
            Ok(target) => target,
            Err(error) => {
                self.update(|status| status.stopped = Some(format!("{error:#}")));
                return Err(error);
            }
        };
        let scale = self.config.scale;
        let target = (value * scale).round() as i64;
        if target <= 0 {
            let reason = format!("source value {value} is below one atom at scale {scale}");
            self.update(|status| status.stopped = Some(reason.clone()));
            bail!(reason);
        }
        self.update(|status| {
            status.stopped = None;
            status.target = Some(value);
        });

        let Some(post) = decide(
            &slot,
            target,
            (confidence * scale).round() as u64,
            now as i64,
            &self.config.policy(),
            &self.config.caps,
        ) else {
            return Ok(None);
        };
        if passes
            .blockhash
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(20))
        {
            passes.blockhash = Some((Instant::now(), self.chain.latest_blockhash().await?));
        }
        let blockhash = passes.blockhash.as_ref().expect("set above").1;
        let (wire, signature) = sign_transaction(&self.key, &[encode(&post)], &blockhash)?;
        self.sender
            .send_transaction(&wire)
            .await
            .context("sending the post")?;
        passes.pending = Some((post.publish_time, b58(&signature)));
        self.update(|status| {
            status.posts += 1;
            status.last_value = Some(post.value as f64 / scale);
            status.last_posted_at = Some(now);
        });
        Ok(Some(post))
    }

    /// Wait before the next pass: a full interval after a post, else only
    /// until the slot is due.
    fn next_check(&self, posted: bool) -> Duration {
        let age = self
            .status
            .lock()
            .expect("status lock")
            .onchain_age_s
            .unwrap_or(0);
        let due = self.config.post_when_age_s;
        Duration::from_secs(if posted {
            due.max(1)
        } else {
            due.saturating_sub(age).max(1)
        })
    }

    /// Runs passes forever. After an error the wait doubles, up to a minute.
    pub async fn run<C, F, E>(self: Arc<Self>, compute: C, encode: E)
    where
        C: Fn() -> F,
        F: Future<Output = Result<Reading>>,
        E: Fn(&Post) -> Instruction,
    {
        let mut passes = Passes::default();
        let mut backoff = self.first_backoff();
        loop {
            let wait = self
                .turn(&mut passes, &mut backoff, &compute, &encode)
                .await;
            tokio::time::sleep(wait).await;
        }
    }

    fn first_backoff(&self) -> Duration {
        Duration::from_secs(self.config.post_when_age_s.max(1))
    }

    /// One pass and what it means for the loop: the wait before the next
    /// one. An error is counted, logged and backed off from.
    async fn turn<C, F, E>(
        &self,
        passes: &mut Passes,
        backoff: &mut Duration,
        compute: &C,
        encode: &E,
    ) -> Duration
    where
        C: Fn() -> F,
        F: Future<Output = Result<Reading>>,
        E: Fn(&Post) -> Instruction,
    {
        match self.step(passes, compute, encode).await {
            Ok(post) => {
                *backoff = self.first_backoff();
                self.next_check(post.is_some())
            }
            Err(error) => {
                *backoff = (*backoff * 2).min(Duration::from_secs(60));
                passes.blockhash = None;
                self.update(|status| {
                    status.errors += 1;
                    status.last_error = Some(format!("{error:#}").chars().take(300).collect());
                });
                tracing::warn!("reporter: {error:#}");
                *backoff
            }
        }
    }
}

/// Several slots driven by one loop and one key: a [`Reporter`] for each,
/// taken in turn. Each slot keeps its own status, its own posting schedule
/// and its own backoff, and posts in its own transaction, so a slot whose
/// source is down or whose post the program refuses does not hold up the
/// others.
///
/// `compute` and `encode` take the slot's position in the list given to
/// [`Reporters::new`].
pub struct Reporters {
    slots: Vec<Reporter>,
}

impl Reporters {
    /// One reporter for each `(account, slot offset)`, all signing with
    /// `key` and sharing `config`.
    pub fn new(
        chain_url: &str,
        send_url: &str,
        key: &Keypair,
        slots: &[(Pubkey, usize)],
        config: ReporterConfig,
    ) -> Result<Self> {
        let slots = slots
            .iter()
            .map(|(account, offset)| {
                Reporter::new(
                    chain_url,
                    send_url,
                    key.clone(),
                    *account,
                    *offset,
                    config.clone(),
                )
            })
            .collect::<Result<_>>()?;
        Ok(Self { slots })
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The status of each slot, in order, shared with the status endpoint.
    pub fn statuses(&self) -> Vec<Arc<Mutex<ReporterStatus>>> {
        self.slots.iter().map(Reporter::status).collect()
    }

    /// One pass of every slot in turn: [`Reporter::step`] for each, with
    /// its own `passes` entry (one per slot, as [`Reporters::passes`]
    /// makes them).
    pub async fn step<C, F, E>(
        &self,
        passes: &mut [Passes],
        compute: &C,
        encode: &E,
    ) -> Vec<Result<Option<Post>>>
    where
        C: Fn(usize) -> F,
        F: Future<Output = Result<Reading>>,
        E: Fn(usize, &Post) -> Instruction,
    {
        assert_eq!(passes.len(), self.slots.len(), "one Passes for each slot");
        let mut results = Vec::with_capacity(self.slots.len());
        for (index, (slot, passes)) in self.slots.iter().zip(passes).enumerate() {
            let result = slot
                .step(passes, &|| compute(index), &|post| encode(index, post))
                .await;
            results.push(result);
        }
        results
    }

    /// Fresh state for [`Reporters::step`]: one entry for each slot.
    pub fn passes(&self) -> Vec<Passes> {
        self.slots.iter().map(|_| Passes::default()).collect()
    }

    /// Runs every slot forever in this one task. A slot is visited when
    /// its own wait is over; the task sleeps until the next one is due.
    pub async fn run<C, F, E>(self: Arc<Self>, compute: C, encode: E)
    where
        C: Fn(usize) -> F,
        F: Future<Output = Result<Reading>>,
        E: Fn(usize, &Post) -> Instruction,
    {
        if self.slots.is_empty() {
            return;
        }
        let mut passes = self.passes();
        let mut backoffs: Vec<Duration> = self.slots.iter().map(Reporter::first_backoff).collect();
        let mut due = vec![tokio::time::Instant::now(); self.slots.len()];
        loop {
            for (index, slot) in self.slots.iter().enumerate() {
                if due[index] > tokio::time::Instant::now() {
                    continue;
                }
                let wait = slot
                    .turn(
                        &mut passes[index],
                        &mut backoffs[index],
                        &|| compute(index),
                        &|post| encode(index, post),
                    )
                    .await;
                due[index] = tokio::time::Instant::now() + wait;
            }
            let next = due.iter().min().expect("at least one slot");
            tokio::time::sleep_until(*next).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use serde_json::{json, Value};

    use super::*;
    use crate::solana::AccountMeta;

    const SCALE: f64 = 1e5;
    const OFFSET: usize = 16;

    /// A JSON-RPC endpoint that serves one account and records what is sent.
    #[derive(Clone, Default)]
    struct Chain {
        account: Arc<Mutex<Option<Vec<u8>>>>,
        sent: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl Chain {
        fn set_slot(&self, slot: Slot) {
            let mut data = vec![0u8; OFFSET];
            data.extend_from_slice(&slot.value.to_le_bytes());
            data.extend_from_slice(&slot.confidence.to_le_bytes());
            data.extend_from_slice(&slot.publish_time.to_le_bytes());
            data.extend_from_slice(&slot.sequence.to_le_bytes());
            *self.account.lock().unwrap() = Some(data);
        }

        async fn serve(&self) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let chain = self.clone();
            let app = axum::Router::new().route(
                "/",
                axum::routing::post(move |axum::Json(request): axum::Json<Value>| {
                    let chain = chain.clone();
                    async move {
                        let result = match request["method"].as_str().unwrap_or_default() {
                            "getMultipleAccounts" => {
                                let account = chain.account.lock().unwrap().clone();
                                json!({ "value": [account.map(|data| json!({ "data": [B64.encode(data), "base64"] }))] })
                            }
                            "getLatestBlockhash" => json!({ "value": { "blockhash": "11111111111111111111111111111111" } }),
                            "sendTransaction" => {
                                let wire = B64.decode(request["params"][0].as_str().unwrap()).unwrap();
                                chain.sent.lock().unwrap().push(wire);
                                json!("signature")
                            }
                            other => panic!("unexpected RPC call {other}"),
                        };
                        axum::Json(json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
                    }
                }),
            );
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            url
        }
    }

    fn config() -> ReporterConfig {
        ReporterConfig {
            post_when_age_s: 4,
            post_when_moved_bps: 20,
            source_max_age_s: 600,
            scale: SCALE,
            caps: Caps::DEFAULT,
        }
    }

    /// The post instruction a product would build: opcode 3, then the three fields.
    fn encode(post: &Post) -> Instruction {
        let mut data = vec![3u8];
        data.extend_from_slice(&post.value.to_le_bytes());
        data.extend_from_slice(&post.confidence.to_le_bytes());
        data.extend_from_slice(&post.publish_time.to_le_bytes());
        Instruction {
            program_id: [9; 32],
            accounts: vec![AccountMeta {
                pubkey: [8; 32],
                is_signer: false,
                is_writable: true,
            }],
            data,
        }
    }

    async fn reporter(chain: &Chain) -> Reporter {
        let url = chain.serve().await;
        Reporter::new(
            &url,
            &url,
            Keypair::from_seed(&[7; 32]),
            [8; 32],
            OFFSET,
            config(),
        )
        .unwrap()
    }

    fn fresh(value: f64) -> Reading {
        Reading {
            value: Some(value),
            confidence: 0.05,
            as_of: Some(now_s() - 30),
            degraded: false,
            reasons: vec![],
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[tokio::test]
    async fn a_due_slot_gets_a_post_and_the_post_is_seen_landing() {
        let chain = Chain::default();
        let now = now_s() as i64;
        chain.set_slot(Slot {
            value: 13_970_000,
            confidence: 0,
            publish_time: now - 10,
            sequence: 5,
        });
        let reporter = reporter(&chain).await;
        let mut passes = Passes::default();

        let post = reporter
            .step(&mut passes, &|| async { Ok(fresh(139.71)) }, &encode)
            .await
            .unwrap()
            .expect("a post");
        assert_eq!((post.value, post.confidence), (13_971_000, 5_000));
        assert!((now - 1..=now + 1).contains(&post.publish_time), "{post:?}");
        let sent = chain.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert!(
            contains(&sent[0], &encode(&post).data),
            "the signed transaction carries the encoded post"
        );
        assert!(
            contains(&sent[0], &Keypair::from_seed(&[7; 32]).pubkey()),
            "signed by the reporter key"
        );
        let status = reporter.status().lock().unwrap().clone();
        assert_eq!(
            (status.posts, status.landed_posts, status.stopped),
            (1, 0, None)
        );
        assert_eq!(
            (status.target, status.last_value),
            (Some(139.71), Some(139.71))
        );

        // The chain now carries the post: the next pass sees it landed and
        // has nothing to send.
        chain.set_slot(Slot {
            value: post.value,
            confidence: post.confidence,
            publish_time: post.publish_time,
            sequence: 6,
        });
        let again = reporter
            .step(&mut passes, &|| async { Ok(fresh(139.71)) }, &encode)
            .await
            .unwrap();
        assert_eq!(again, None);
        let status = reporter.status().lock().unwrap().clone();
        assert_eq!((status.posts, status.landed_posts), (1, 1));
        // A wire transaction is one signature count byte, then the signature.
        assert_eq!(status.last_landed_signature, Some(b58(&sent[0][1..65])));
        assert_eq!(chain.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_stale_or_degraded_source_stops_the_reporter() {
        let chain = Chain::default();
        chain.set_slot(Slot {
            value: 13_970_000,
            confidence: 0,
            publish_time: now_s() as i64 - 60,
            sequence: 5,
        });
        let reporter = reporter(&chain).await;
        let mut passes = Passes::default();

        let stale = Reading {
            as_of: Some(now_s() - 601),
            ..fresh(139.7)
        };
        let error = reporter
            .step(&mut passes, &|| async { Ok(stale.clone()) }, &encode)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("s old"), "{error:#}");
        let status = reporter.status().lock().unwrap().clone();
        assert!(
            status
                .stopped
                .as_deref()
                .is_some_and(|reason| reason.contains("limit 600 s")),
            "{status:?}"
        );
        assert_eq!(
            status.onchain_age_s.map(|age| age >= 60),
            Some(true),
            "the chain is still read"
        );

        let degraded = Reading {
            degraded: true,
            reasons: vec!["quorum: 1 of 4".into()],
            ..fresh(139.7)
        };
        assert!(reporter
            .step(&mut passes, &|| async { Ok(degraded.clone()) }, &encode)
            .await
            .is_err());
        assert!(reporter
            .status()
            .lock()
            .unwrap()
            .stopped
            .as_deref()
            .is_some_and(|reason| reason.contains("quorum")));

        let unreachable = reporter
            .step(&mut passes, &|| async { Err(anyhow!("HTTP 503")) }, &encode)
            .await
            .unwrap_err();
        assert!(format!("{unreachable:#}").contains("HTTP 503"));
        assert!(reporter
            .status()
            .lock()
            .unwrap()
            .stopped
            .as_deref()
            .is_some_and(|reason| reason.contains("unreachable")));

        // Nothing was sent in any of the three passes, however old the slot is.
        assert!(chain.sent.lock().unwrap().is_empty());

        // The source recovers: posting resumes and the reason clears.
        reporter
            .step(&mut passes, &|| async { Ok(fresh(139.7)) }, &encode)
            .await
            .unwrap()
            .expect("a post");
        assert_eq!(reporter.status().lock().unwrap().stopped, None);
        assert_eq!(chain.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_fresh_unchanged_slot_is_left_alone_and_a_jump_is_walked_in() {
        let chain = Chain::default();
        let now = now_s() as i64;
        chain.set_slot(Slot {
            value: 13_970_000,
            confidence: 0,
            publish_time: now - 1,
            sequence: 5,
        });
        let reporter = reporter(&chain).await;
        let mut passes = Passes::default();
        assert_eq!(
            reporter
                .step(&mut passes, &|| async { Ok(fresh(139.72)) }, &encode)
                .await
                .unwrap(),
            None
        );
        assert!(chain.sent.lock().unwrap().is_empty());

        // The source doubles: the post moves by what the program allows, not to the target.
        let post = reporter
            .step(&mut passes, &|| async { Ok(fresh(279.4)) }, &encode)
            .await
            .unwrap()
            .expect("a post");
        assert!(
            post.value > 13_970_000 && post.value < 13_970_000 * 101 / 100,
            "{post:?}"
        );
        assert_eq!(reporter.status().lock().unwrap().target, Some(279.4));
    }

    /// Two slots in the one account the mock serves: the first at
    /// `OFFSET`, the second right behind it.
    fn two_slots(chain: &Chain, first: Slot, second: Slot) {
        chain.set_slot(first);
        let mut data = chain.account.lock().unwrap().clone().unwrap();
        for word in [
            second.value.to_le_bytes(),
            second.confidence.to_le_bytes(),
            second.publish_time.to_le_bytes(),
            second.sequence.to_le_bytes(),
        ] {
            data.extend_from_slice(&word);
        }
        *chain.account.lock().unwrap() = Some(data);
    }

    /// The post instruction of slot `index`: opcode 3, the index, the fields.
    fn encode_slot(index: usize, post: &Post) -> Instruction {
        let mut instruction = encode(post);
        instruction.data.insert(1, index as u8);
        instruction
    }

    fn old(value: i64, age: i64) -> Slot {
        Slot {
            value,
            confidence: 0,
            publish_time: now_s() as i64 - age,
            sequence: 1,
        }
    }

    async fn reporters(chain: &Chain, config: ReporterConfig) -> Reporters {
        let url = chain.serve().await;
        let slots = [([8; 32], OFFSET), ([8; 32], OFFSET + 32)];
        Reporters::new(&url, &url, &Keypair::from_seed(&[7; 32]), &slots, config).unwrap()
    }

    #[tokio::test]
    async fn several_slots_are_posted_in_one_pass_each_in_its_own_transaction() {
        let chain = Chain::default();
        two_slots(&chain, old(13_970_000, 10), old(6_100_000, 10));
        let reporters = reporters(&chain, config()).await;
        assert_eq!((reporters.len(), reporters.is_empty()), (2, false));
        let mut passes = reporters.passes();
        let values = [139.71, 61.02];
        let compute = |index: usize| async move { Ok(fresh(values[index])) };

        let results = reporters.step(&mut passes, &compute, &encode_slot).await;
        let posts: Vec<Post> = results
            .into_iter()
            .map(|result| result.unwrap().expect("a post"))
            .collect();
        assert_eq!(
            (posts[0].value, posts[1].value),
            (13_971_000, 6_102_000),
            "each slot walks from its own value to its own target"
        );
        let sent = chain.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 2, "one transaction a slot");
        for (index, wire) in sent.iter().enumerate() {
            assert!(contains(wire, &encode_slot(index, &posts[index]).data));
            assert!(!contains(
                wire,
                &encode_slot(1 - index, &posts[1 - index]).data
            ));
            assert!(contains(wire, &Keypair::from_seed(&[7; 32]).pubkey()));
        }
        let statuses = reporters.statuses();
        for (index, status) in statuses.iter().enumerate() {
            let status = status.lock().unwrap().clone();
            assert_eq!((status.posts, status.stopped), (1, None));
            assert_eq!(status.target, Some(values[index]));
        }

        // Both land: the next pass sees it and sends nothing.
        two_slots(
            &chain,
            Slot {
                sequence: 2,
                ..slot_of(&posts[0])
            },
            Slot {
                sequence: 2,
                ..slot_of(&posts[1])
            },
        );
        let results = reporters.step(&mut passes, &compute, &encode_slot).await;
        assert!(results.iter().all(|result| matches!(result, Ok(None))));
        assert_eq!(chain.sent.lock().unwrap().len(), 2);
        for (index, status) in statuses.iter().enumerate() {
            let status = status.lock().unwrap().clone();
            assert_eq!(status.landed_posts, 1);
            assert_eq!(status.last_landed_signature, Some(b58(&sent[index][1..65])));
        }
    }

    fn slot_of(post: &Post) -> Slot {
        Slot {
            value: post.value,
            confidence: post.confidence,
            publish_time: post.publish_time,
            sequence: 0,
        }
    }

    #[tokio::test]
    async fn a_slot_whose_source_is_down_does_not_hold_up_the_others() {
        let chain = Chain::default();
        two_slots(&chain, old(13_970_000, 60), old(6_100_000, 60));
        let reporters = reporters(&chain, config()).await;
        let mut passes = reporters.passes();
        // The first slot's source is degraded, the second is fine.
        let compute = |index: usize| async move {
            Ok(Reading {
                degraded: index == 0,
                reasons: vec!["quorum: 1 of 4".into()],
                ..fresh(61.0)
            })
        };
        let results = reporters.step(&mut passes, &compute, &encode_slot).await;
        assert!(results[0].is_err());
        let post = results[1]
            .as_ref()
            .unwrap()
            .expect("the healthy slot posts");
        let sent = chain.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert!(contains(&sent[0], &encode_slot(1, &post).data));
        let statuses = reporters.statuses();
        let stopped = statuses[0].lock().unwrap().stopped.clone();
        assert!(stopped.is_some_and(|reason| reason.contains("quorum")));
        assert_eq!(statuses[1].lock().unwrap().stopped, None);
        assert_eq!(
            (
                statuses[0].lock().unwrap().posts,
                statuses[1].lock().unwrap().posts
            ),
            (0, 1)
        );
    }

    #[tokio::test]
    async fn one_loop_drives_every_slot_and_backs_off_only_the_failing_one() {
        let chain = Chain::default();
        two_slots(&chain, old(13_970_000, 60), old(6_100_000, 60));
        let fast = ReporterConfig {
            post_when_age_s: 1,
            ..config()
        };
        let reporters = Arc::new(reporters(&chain, fast).await);
        let statuses = reporters.statuses();
        // The first slot's source never answers; the second always does.
        // Nothing lands (the mock never changes the account), so the
        // healthy slot is due again every second.
        let compute = |index: usize| async move {
            if index == 0 {
                Err(anyhow!("HTTP 503"))
            } else {
                Ok(fresh(61.0))
            }
        };
        let running = tokio::spawn(reporters.clone().run(compute, encode_slot));
        tokio::time::sleep(Duration::from_millis(3_500)).await;
        running.abort();

        let (down, healthy) = (
            statuses[0].lock().unwrap().clone(),
            statuses[1].lock().unwrap().clone(),
        );
        // On an idle machine the healthy slot posts at 0, 1, 2 and 3 s, and
        // the failing one is tried at 0 s and again after its doubled wait
        // of 2 s. The counts are compared, not pinned, so a busy machine
        // does not fail the test.
        assert!(healthy.posts >= 2, "the loop came back: {healthy:?}");
        assert_eq!((healthy.errors, healthy.stopped.clone()), (0, None));
        assert_eq!(down.posts, 0);
        assert!(
            down.errors >= 1 && down.errors < healthy.posts,
            "backed off: {} tries against {} posts",
            down.errors,
            healthy.posts
        );
        assert!(down
            .last_error
            .is_some_and(|error| error.contains("HTTP 503")));
        assert_eq!(chain.sent.lock().unwrap().len() as u64, healthy.posts);
    }

    #[tokio::test]
    async fn no_slots_is_an_empty_loop_that_ends() {
        let chain = Chain::default();
        let url = chain.serve().await;
        let key = Keypair::from_seed(&[7; 32]);
        let none = Arc::new(Reporters::new(&url, &url, &key, &[], config()).unwrap());
        assert!(none.is_empty() && none.statuses().is_empty());
        let compute = |_: usize| async { Ok(fresh(1.0)) };
        assert!(none
            .step(&mut none.passes(), &compute, &encode_slot)
            .await
            .is_empty());
        tokio::time::timeout(Duration::from_secs(1), none.run(compute, encode_slot))
            .await
            .expect("returns at once");
    }

    #[tokio::test]
    async fn a_missing_account_is_an_error_not_a_post() {
        let chain = Chain::default();
        let reporter = reporter(&chain).await;
        let error = reporter
            .step(
                &mut Passes::default(),
                &|| async { Ok(fresh(1.0)) },
                &encode,
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("missing"), "{error:#}");
        assert!(chain.sent.lock().unwrap().is_empty());
    }
}
