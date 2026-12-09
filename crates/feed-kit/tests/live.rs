//! The onchain decoders against the real API. Ignored by default: they need
//! `COINGECKO_API_KEY` (and `COINGECKO_PLAN=pro` for a paid key) and spend
//! six calls. Nothing is recorded.
//!
//! ```sh
//! cargo test -p feed-kit --test live -- --ignored --nocapture
//! ```
//!
//! Every lifted field is asserted present, because the decoders answer
//! `None` for a field name they get wrong and would otherwise pass.

use std::sync::Arc;

use feed_kit::budget::Budget;
use feed_kit::client::Client;
use feed_kit::plan::Plan;

const NETWORK: &str = "solana";
const WSOL: &str = "So11111111111111111111111111111111111111112";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

fn client() -> Client {
    let plan = Plan::from_env().expect("COINGECKO_API_KEY");
    let budget = Arc::new(Budget::from_env(plan.kind).expect("budget"));
    Client::new(plan, budget).expect("client")
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn token_pools_then_pools_multi_with_composition() {
    let client = client();
    let pools = client
        .onchain_token_pools(NETWORK, WSOL, 1, &[])
        .await
        .expect("token pools");
    assert!(pools.len() >= 5, "{} pools", pools.len());
    let top = &pools[0];
    assert!(!top.address.is_empty());
    for (name, present) in [
        ("name", top.name.is_some()),
        ("dex", top.dex.is_some()),
        ("base_token", top.base_token.is_some()),
        ("quote_token", top.quote_token.is_some()),
        ("created_at", top.created_at.is_some()),
        ("base_price_usd", top.base_price_usd.is_some()),
        ("quote_price_usd", top.quote_price_usd.is_some()),
        ("reserve_usd", top.reserve_usd.is_some()),
        ("volume_usd_h24", top.volume_usd_h24.is_some()),
    ] {
        assert!(present, "token pools: {name} missing in {}", top.attributes);
    }
    assert!(feed_kit::client::unix_from_rfc3339(top.created_at.as_deref().unwrap()).is_some());

    let addresses: Vec<&str> = pools.iter().take(3).map(|p| p.address.as_str()).collect();
    let detailed = client
        .onchain_pools_multi(NETWORK, &addresses, &[("include_composition", "true")])
        .await
        .expect("pools multi");
    assert_eq!(detailed.len(), addresses.len());
    for pool in &detailed {
        assert!(
            pool.base_liquidity_usd.is_some() && pool.quote_liquidity_usd.is_some(),
            "composition missing for {}: {}",
            pool.address,
            pool.attributes
        );
        let (base, quote, both) = (
            pool.base_liquidity_usd.unwrap(),
            pool.quote_liquidity_usd.unwrap(),
            pool.reserve_usd.expect("reserve"),
        );
        // The two sides are the reserve, to rounding and price drift.
        assert!(
            ((base + quote) / both - 1.0).abs() < 0.05,
            "{base} + {quote} against {both}"
        );
    }
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn tokens_multi() {
    let tokens = client()
        .onchain_tokens_multi(NETWORK, &[WSOL, USDC])
        .await
        .expect("tokens multi");
    assert_eq!(tokens.len(), 2);
    for token in &tokens {
        assert!(token.address == WSOL || token.address == USDC);
        for (name, present) in [
            ("symbol", token.symbol.is_some()),
            ("decimals", token.decimals.is_some()),
            ("coingecko_coin_id", token.coingecko_coin_id.is_some()),
            ("price_usd", token.price_usd.is_some()),
            ("fdv_usd", token.fdv_usd.is_some()),
            ("total_reserve_usd", token.total_reserve_usd.is_some()),
            ("volume_usd_h24", token.volume_usd_h24.is_some()),
            ("top_pools", !token.top_pools.is_empty()),
        ] {
            assert!(
                present,
                "tokens multi: {name} missing in {}",
                token.attributes
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn pool_candles() {
    let client = client();
    let pools = client
        .onchain_token_pools(NETWORK, WSOL, 1, &[])
        .await
        .expect("token pools");
    let candles = client
        .pool_ohlcv(NETWORK, &pools[0].address, "hour", 1, 24)
        .await
        .expect("candles");
    // Hours with no trade are left out, so only "some" can be asked for.
    assert!(
        !candles.is_empty() && candles.len() <= 24,
        "{} candles",
        candles.len()
    );
    assert!(
        candles.windows(2).all(|pair| pair[0].time > pair[1].time),
        "newest first"
    );
    for candle in &candles {
        assert!(candle.low <= candle.open && candle.open <= candle.high);
        assert!(candle.low <= candle.close && candle.close <= candle.high);
        assert!(candle.low > 0.0 && candle.volume >= 0.0);
    }
}
