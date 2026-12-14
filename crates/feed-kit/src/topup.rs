//! Keeps a delegated fee payer funded in the rollup, lifted from the Equinox
//! market maker. The program's delegated payer account pays MagicBlock's
//! commit fees, so one that runs down to rent makes every commit fail with
//! `InsufficientFundsForRent`. This job checks the account's rollup balance
//! and, when it is low, sends lamports from the keeper key on Solana with
//! MagicBlock's delegated-lamports transfer.
//!
//! A top-up it has sent is in flight until the rollup balance rises above
//! what it was when it was sent, the transaction fails on Solana, or
//! [`IN_FLIGHT`] passes; meanwhile a low balance sends nothing more. On the
//! local rollup a top-up lands in about 0.8 s against a 60 s period, but a
//! landing slower than the period would otherwise be paid twice.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rand::RngCore;
use rollup_kit::magicblock::DELEGATION_PROGRAM_ID;
use serde_json::json;

use crate::rpc::Rpc;
use crate::solana::{
    b58, find_program_address, pubkey, sign_transaction, AccountMeta, Instruction, Keypair, Pubkey,
};

/// MagicBlock's ephemeral SPL token program, which handles delegated lamport transfers.
const EPHEMERAL_SPL_PROGRAM: &str = "SPLxh1LVZzEkX99H6rqYizhytLWPZVV296zyYDPagv2";
const SYSTEM_PROGRAM: Pubkey = [0; 32];
const LAMPORTS_PER_SOL: u64 = 1_000_000_000;

/// How long a sent top-up counts as in flight. A transaction lands only
/// while its blockhash is among the last 150, about a minute; past this it
/// can no longer land and another is sent.
pub const IN_FLIGHT: Duration = Duration::from_secs(90);

/// The last top-up sent.
struct Sent {
    signature: String,
    at: Instant,
    /// The rollup balance when it was sent.
    balance: u64,
}

/// MagicBlock `lamportsDelegatedTransferIx` (ephemeral-rollups-kit): move `amount`
/// lamports from `payer` on Solana to the delegated account `destination` in the rollup.
pub fn delegated_lamports_transfer(
    payer: &Pubkey,
    destination: &Pubkey,
    amount: u64,
    salt: &[u8; 32],
) -> Result<Instruction> {
    let program = pubkey(EPHEMERAL_SPL_PROGRAM)?;
    let delegation = DELEGATION_PROGRAM_ID.to_bytes();
    let rent = find_program_address(&[b"rent"], &program);
    let lamports = find_program_address(&[b"lamports", payer, destination, salt], &program);
    let meta = |pubkey: Pubkey, is_signer: bool, is_writable: bool| AccountMeta {
        pubkey,
        is_signer,
        is_writable,
    };
    let mut data = Vec::with_capacity(41);
    data.push(20);
    data.extend_from_slice(&amount.to_le_bytes());
    data.extend_from_slice(salt);
    Ok(Instruction {
        program_id: program,
        accounts: vec![
            meta(*payer, true, true),
            meta(rent, false, true),
            meta(lamports, false, true),
            meta(program, false, false),
            meta(
                find_program_address(&[b"buffer", &lamports], &program),
                false,
                true,
            ),
            meta(
                find_program_address(&[b"delegation", &lamports], &delegation),
                false,
                true,
            ),
            meta(
                find_program_address(&[b"delegation-metadata", &lamports], &delegation),
                false,
                true,
            ),
            meta(delegation, false, false),
            meta(SYSTEM_PROGRAM, false, false),
            meta(*destination, false, true),
            meta(
                find_program_address(&[b"delegation", destination], &delegation),
                false,
                false,
            ),
        ],
        data,
    })
}

pub struct TopUp {
    rollup: Rpc,
    l1: Rpc,
    sender: Rpc,
    key: Keypair,
    account: Pubkey,
    /// Names the account in logs.
    label: String,
    /// Top up when the account's rollup balance falls below this.
    min: u64,
    /// How much to send each time.
    amount: u64,
    in_flight: Mutex<Option<Sent>>,
}

impl TopUp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rollup_url: &str,
        l1_url: &str,
        send_url: &str,
        key: Keypair,
        account: Pubkey,
        label: String,
        min_sol: f64,
        amount_sol: f64,
    ) -> Result<Self> {
        let lamports = |sol: f64| (sol * LAMPORTS_PER_SOL as f64) as u64;
        Ok(Self {
            rollup: Rpc::new(rollup_url)?,
            l1: Rpc::new(l1_url)?,
            // A top-up is paid on Solana: one that would fail is refused, not landed.
            sender: Rpc::new(send_url)?.with_fallback(l1_url).with_preflight(),
            key,
            account,
            label,
            min: lamports(min_sol),
            amount: lamports(amount_sol),
            in_flight: Mutex::new(None),
        })
    }

    pub async fn run(self: Arc<Self>, every: Duration) {
        loop {
            if let Err(error) = self.check().await {
                tracing::warn!(account = %self.label, "top-up: {error:#}");
            }
            tokio::time::sleep(every).await;
        }
    }

    async fn balance(rpc: &Rpc, key: &Pubkey) -> Result<u64> {
        let result = rpc
            .call(
                "getBalance",
                json!([b58(key), { "commitment": "confirmed" }]),
            )
            .await?;
        result["value"].as_u64().context("getBalance: no value")
    }

    async fn l1_balance(&self, key: &Pubkey) -> Result<u64> {
        // The normal Devnet endpoint supports getBalance. Some gateways only
        // expose account reads, so retain that route as a fallback.
        if let Ok(balance) = Self::balance(&self.l1, key).await {
            return Ok(balance);
        }
        let result = self
            .l1
            .call(
                "getAccountInfo",
                json!([b58(key), { "encoding": "base64", "commitment": "confirmed" }]),
            )
            .await?;
        result["value"]["lamports"]
            .as_u64()
            .context("getAccountInfo: no keeper balance")
    }

    /// True when Solana reports `signature` failed; false while it is
    /// unknown, pending or landed.
    async fn failed(&self, signature: &str) -> bool {
        self.l1
            .call("getSignatureStatuses", json!([[signature]]))
            .await
            .is_ok_and(|result| {
                let status = &result["value"][0];
                !status.is_null() && !status["err"].is_null()
            })
    }

    async fn check(&self) -> Result<()> {
        let before = Self::balance(&self.rollup, &self.account)
            .await
            .context("reading the rollup balance")?;
        if before >= self.min {
            *self.in_flight.lock().unwrap() = None;
            return Ok(());
        }
        let last = self.in_flight.lock().unwrap().take();
        if let Some(sent) = last {
            if before <= sent.balance
                && sent.at.elapsed() < IN_FLIGHT
                && !self.failed(&sent.signature).await
            {
                tracing::info!(account = %self.label, before, signature = %sent.signature, "a top-up is in flight; not sending another");
                *self.in_flight.lock().unwrap() = Some(sent);
                return Ok(());
            }
        }
        let payer = self.key.pubkey();
        let available = self
            .l1_balance(&payer)
            .await
            .context("reading the keeper's balance")?;
        // Keep enough behind for the keeper's own fees and price posts.
        if available < self.amount + LAMPORTS_PER_SOL / 10 {
            anyhow::bail!(
                "{} is low ({before} lamports) but the keeper {} holds only {available}; fund it",
                self.label,
                b58(&payer)
            );
        }
        let mut salt = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut salt);
        let instruction = delegated_lamports_transfer(&payer, &self.account, self.amount, &salt)?;
        let blockhash = self.l1.latest_blockhash().await?;
        let (wire, _) = sign_transaction(&self.key, &[instruction], &blockhash)?;
        let signature = self.sender.send_transaction(&wire).await?;
        tracing::info!(account = %self.label, before, amount = self.amount, %signature, "topped up the rollup balance");
        *self.in_flight.lock().unwrap() = Some(Sent {
            signature,
            at: Instant::now(),
            balance: before,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// A JSON-RPC endpoint playing the rollup and Solana at once: the
    /// account's balance is `state.0`, the keeper is rich, sends are
    /// counted in `state.1`, and every signature's status is `state.2`.
    type State = Arc<Mutex<(u64, u64, Value)>>;
    async fn chain(account: Pubkey) -> (String, State) {
        let state: State = Arc::new(Mutex::new((0, 0, Value::Null)));
        let shared = state.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(move |axum::Json(call): axum::Json<Value>| {
                let state = shared.clone();
                async move {
                    let mut s = state.lock().unwrap();
                    let result = match call["method"].as_str().unwrap() {
                        "getBalance" if call["params"][0] == b58(&account) => json!({ "value": s.0 }),
                        "getBalance" => json!({ "value": 10 * LAMPORTS_PER_SOL }),
                        "getLatestBlockhash" => json!({ "value": { "blockhash": b58(&[9; 32]), "lastValidBlockHeight": 1 } }),
                        "sendTransaction" => {
                            s.1 += 1;
                            json!(format!("signature-{}", s.1))
                        }
                        "getSignatureStatuses" => json!({ "value": [s.2.clone()] }),
                        other => panic!("unexpected {other}"),
                    };
                    axum::Json(json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, state)
    }

    #[tokio::test]
    async fn a_top_up_in_flight_is_not_sent_again() {
        let account = [5; 32];
        let (url, state) = chain(account).await;
        let job = TopUp::new(
            &url,
            &url,
            &url,
            Keypair::from_seed(&[1; 32]),
            account,
            "payer".into(),
            0.1,
            0.2,
        )
        .unwrap();
        let set = |balance: u64, status: Value| {
            let mut s = state.lock().unwrap();
            (s.0, s.2) = (balance, status);
        };
        let sends = || state.lock().unwrap().1;

        // Low: one top-up. Still low, nothing heard of it: no second one.
        set(1_000, Value::Null);
        job.check().await.unwrap();
        job.check().await.unwrap();
        assert_eq!(sends(), 1);
        // Seen on Solana but not yet in the rollup: still waiting.
        set(
            1_000,
            json!({ "err": null, "confirmationStatus": "confirmed" }),
        );
        job.check().await.unwrap();
        assert_eq!(sends(), 1);
        // It failed on Solana: another is sent.
        set(
            1_000,
            json!({ "err": { "InstructionError": [0, "Custom"] } }),
        );
        job.check().await.unwrap();
        assert_eq!(sends(), 2);
        // The rollup balance rose but is still under the minimum: that one
        // landed, so the next is sent.
        set(2_000, Value::Null);
        job.check().await.unwrap();
        assert_eq!(sends(), 3);
        // Heard of nowhere for longer than a blockhash lives: sent again.
        job.in_flight.lock().unwrap().as_mut().unwrap().at -= IN_FLIGHT;
        job.check().await.unwrap();
        assert_eq!(sends(), 4);
        // Funded: nothing sent and nothing left in flight.
        set(LAMPORTS_PER_SOL, Value::Null);
        job.check().await.unwrap();
        assert_eq!(sends(), 4);
        assert!(job.in_flight.lock().unwrap().is_none());
    }

    // Expected values from @magicblock-labs/ephemeral-rollups-kit's
    // lamportsDelegatedTransferIx for the same inputs.
    #[test]
    fn matches_magicblock_kit_layout() {
        let payer = pubkey("7JuUhGGGcu2t2De6VQecNCqhWPwu8QzmztWXW9kYNKFz").unwrap();
        let core = pubkey("2QtGrh5xcTTndFTxUD7hEShSQdfAhyT8Z4nPGyTF9VSj").unwrap();
        let ix = delegated_lamports_transfer(&payer, &core, 500_000_000, &[7u8; 32]).unwrap();
        let expected: &[&str] = &include!("topup_expected.txt");
        let got: Vec<String> = ix
            .accounts
            .iter()
            .map(|a| format!("{} {} {}", b58(&a.pubkey), a.is_signer, a.is_writable))
            .collect();
        assert_eq!(got, expected);
        assert_eq!(ix.data.len(), 41);
        assert_eq!(ix.data[0], 20);
        assert_eq!(
            u64::from_le_bytes(ix.data[1..9].try_into().unwrap()),
            500_000_000
        );
        assert_eq!(&ix.data[9..], &[7u8; 32]);
    }
}
