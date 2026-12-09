//! Off-chain half of rollup-kit: everything a product's Rust service needs
//! to turn CoinGecko data into reference values in a rollup account.
//!
//! * [`plan`], [`client`]: CoinGecko REST client. The key travels in a
//!   header only and never reaches a log, an error or a URL.
//! * [`budget`]: per-minute bucket and monthly call budget.
//! * [`cache`]: in-memory TTL map with a hard 24-hour ceiling. Nothing here
//!   writes CoinGecko data to disk.
//! * [`reference`]: the pure decisions of a reporter (walk in under the
//!   program's move cap, refuse degraded or stale input).
//! * [`reporter`]: the loop that reads the on-chain slot and posts.
//! * [`status`]: `/status` and `/healthz`.
//! * [`solana`], [`rpc`], [`topup`]: signing, JSON-RPC and the delegated
//!   fee payer top-up, lifted from the Equinox market maker.
//!
//! The `ws` cargo feature is reserved for CoinGecko's WebSocket stream and
//! is **not built**: it needs a paid key to test against.

pub mod budget;
pub mod cache;
pub mod client;
pub mod plan;
pub mod reference;
pub mod reporter;
pub mod rpc;
pub mod solana;
pub mod status;
pub mod topup;

/// Unix time in seconds.
pub fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
