//! The decoders against the real API. Ignored by default: they need
//! `COINGECKO_API_KEY` (and `COINGECKO_PLAN=pro` for a paid key) and spend
//! fifteen calls, plus one on the keyless public API. Nothing is recorded.
//!
//! ```sh
//! cargo test -p feed-kit --test live -- --ignored --nocapture
//! ```
//!
//! Every lifted field is asserted present, because the decoders answer
//! `None` for a field name they get wrong and would otherwise pass.

use std::sync::Arc;

use feed_kit::budget::Budget;
use feed_kit::client::{unix_from_rfc3339, Client};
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

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn pool_trades() {
    let client = client();
    let pools = client
        .onchain_token_pools(NETWORK, WSOL, 1, &[])
        .await
        .expect("token pools");
    let pool = &pools[0];
    let trades = client
        .onchain_pool_trades(NETWORK, &pool.address, &[])
        .await
        .expect("trades");
    assert!(
        !trades.is_empty() && trades.len() <= 300,
        "{} trades",
        trades.len()
    );
    let sides = [pool.base_token.as_deref(), pool.quote_token.as_deref()];
    for trade in &trades {
        for (name, present) in [
            ("tx_hash", trade.tx_hash.is_some()),
            ("tx_from", trade.tx_from.is_some()),
            ("block_number", trade.block_number.is_some()),
            ("block_timestamp", trade.block_timestamp.is_some()),
            ("kind", trade.kind.is_some()),
            ("from_token", trade.from_token.is_some()),
            ("to_token", trade.to_token.is_some()),
            ("from_amount", trade.from_amount.is_some()),
            ("to_amount", trade.to_amount.is_some()),
            ("price_from_usd", trade.price_from_usd.is_some()),
            ("price_to_usd", trade.price_to_usd.is_some()),
            ("volume_usd", trade.volume_usd.is_some()),
            ("is_anomalous", trade.is_anomalous.is_some()),
        ] {
            assert!(present, "trades: {name} missing in {}", trade.attributes);
        }
        assert!(matches!(trade.kind.as_deref(), Some("buy" | "sell")));
        assert!(unix_from_rfc3339(trade.block_timestamp.as_deref().unwrap()).is_some());
        // A trade swaps the pool's two tokens, one way or the other.
        assert!(sides.contains(&trade.from_token.as_deref()));
        assert!(sides.contains(&trade.to_token.as_deref()));
        assert_ne!(trade.from_token, trade.to_token);
        // What was given, at its price, is the dollar volume.
        let given = trade.from_amount.unwrap() * trade.price_from_usd.unwrap();
        let volume = trade.volume_usd.unwrap();
        assert!(
            (given / volume - 1.0).abs() < 0.05,
            "{given} against {volume}"
        );
    }
    assert!(
        trades
            .windows(2)
            .all(|pair| pair[0].block_number >= pair[1].block_number),
        "newest first"
    );

    // The filter is passed through.
    let large = client
        .onchain_pool_trades(
            NETWORK,
            &pool.address,
            &[("trade_volume_in_usd_greater_than", "1000")],
        )
        .await
        .expect("filtered trades");
    assert!(large
        .iter()
        .all(|trade| trade.volume_usd.unwrap() > 1_000.0));
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn token_info() {
    let client = client();
    // USDC can be frozen and minted; wrapped SOL cannot.
    for (mint, symbol, can_freeze) in [(USDC, "USDC", true), (WSOL, "SOL", false)] {
        let info = client
            .onchain_token_info(NETWORK, mint)
            .await
            .expect("token info");
        assert_eq!(info.address, mint);
        for (name, present) in [
            ("name", info.name.is_some()),
            ("symbol", info.symbol.is_some()),
            ("decimals", info.decimals.is_some()),
            ("coingecko_coin_id", info.coingecko_coin_id.is_some()),
            ("image_url", info.image_url.is_some()),
            // Empty for both of these tokens, but always a list.
            ("categories", info.attributes["categories"].is_array()),
            ("gt_score", info.gt_score.is_some()),
            ("holders", info.holders.is_some()),
            ("mint_authority", info.mint_authority.is_some()),
            ("freeze_authority", info.freeze_authority.is_some()),
        ] {
            assert!(present, "token info: {name} missing in {}", info.attributes);
        }
        assert_eq!(info.symbol.as_deref(), Some(symbol));
        assert_eq!(info.can_freeze(), Some(can_freeze), "{symbol}");
        assert_eq!(info.can_mint(), Some(can_freeze), "{symbol}");
    }
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn market_chart() {
    let client = client();
    let now = feed_kit::now_s() as i64;
    // Thirty days come hourly, and daily when asked for.
    for (extra, least, spacing) in [
        (&[][..], 24 * 29, 3_600),
        (&[("interval", "daily")][..], 29, 86_400),
    ] {
        let chart = client
            .market_chart("solana", "usd", "30", extra)
            .await
            .expect("market chart");
        assert!(chart.prices.len() >= least, "{} rows", chart.prices.len());
        assert_eq!(chart.market_caps.len(), chart.prices.len());
        assert_eq!(chart.total_volumes.len(), chart.prices.len());
        let (times, closes) = chart.bars();
        assert_eq!(times.len(), chart.prices.len(), "every row has a price");
        assert!(closes.iter().all(|close| *close > 0.0));
        assert!(
            times.windows(2).all(|pair| pair[0] < pair[1]),
            "oldest first"
        );
        // Seconds, not milliseconds: the last row is now, the first a
        // month ago, and rows sit one spacing apart.
        assert!((now - times[times.len() - 1]).abs() < 2 * 3_600);
        assert!((now - times[0] - 30 * 86_400).abs() < 2 * 86_400);
        let step = times[1] - times[0];
        assert!((step - spacing).abs() < spacing / 4, "{step} s apart");
    }
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn derivatives() {
    let client = client();
    let tickers = client.derivatives(250, 1).await.expect("derivatives");
    assert_eq!(tickers.len(), 250, "a full page");
    // Pages do not overlap: page 2 of 100 starts at row 100 of the list
    // (give or take rows that traded places between the two calls).
    let next = client.derivatives(100, 2).await.expect("page 2");
    assert_eq!(next.len(), 100);
    let same = |a: &feed_kit::client::DerivativeTicker| {
        (&a.market, &a.symbol) == (&next[0].market, &next[0].symbol)
    };
    assert!(
        tickers[90..110].iter().any(same),
        "page 2 starts near row 100"
    );
    assert!(!tickers[..90].iter().any(same));

    let perpetuals: Vec<_> = tickers
        .iter()
        .filter(|t| t.contract_type.as_deref() == Some("perpetual"))
        .filter(|t| t.index_id.as_deref() == Some("BTC"))
        .collect();
    assert!(
        perpetuals.len() >= 10,
        "{} BTC perpetuals",
        perpetuals.len()
    );
    // Thin venues leave fields null, so each field must be present on most
    // rows rather than on every one.
    let on = |has: &dyn Fn(&feed_kit::client::DerivativeTicker) -> bool| {
        perpetuals.iter().filter(|t| has(t)).count()
    };
    for (name, present) in [
        ("market", on(&|t| t.market.is_some())),
        ("exchange_id", on(&|t| t.exchange_id.is_some())),
        ("symbol", on(&|t| t.symbol.is_some())),
        ("coin_id", on(&|t| t.coin_id.as_deref() == Some("bitcoin"))),
        ("price", on(&|t| t.price.is_some())),
        ("index", on(&|t| t.index.is_some())),
        ("basis", on(&|t| t.basis.is_some())),
        ("spread", on(&|t| t.spread.is_some())),
        ("funding_rate", on(&|t| t.funding_rate.is_some())),
        ("open_interest", on(&|t| t.open_interest.is_some())),
        ("volume_24h", on(&|t| t.volume_24h.is_some())),
        ("last_traded_at", on(&|t| t.last_traded_at.is_some())),
    ] {
        assert!(
            present * 2 > perpetuals.len(),
            "derivatives: {name} on {present} of {} BTC perpetuals",
            perpetuals.len()
        );
    }
    // The price of a bitcoin perpetual is near its index, and funding is a
    // small percentage per interval.
    let near =
        on(&|t| matches!((t.price, t.index), (Some(p), Some(i)) if (p / i - 1.0).abs() < 0.02));
    let small = on(&|t| t.funding_rate.is_some_and(|rate| rate.abs() < 1.0));
    assert!(near * 2 > perpetuals.len(), "{near} near their index");
    assert!(
        small * 2 > perpetuals.len(),
        "{small} with a small funding rate"
    );
    assert!(perpetuals.iter().all(|t| t.expired_at.is_none()));
}

#[tokio::test]
#[ignore = "needs COINGECKO_API_KEY; spends live calls"]
async fn simple_price_in_several_currencies() {
    let client = client();
    let prices = client
        .simple_prices(
            &["usd-coin", "bitcoin", "no-such-coin-id"],
            &["usd", "inr", "ngn"],
        )
        .await
        .expect("simple prices");
    assert_eq!(prices.len(), 2, "the unknown id is left out");
    let now = feed_kit::now_s();
    for id in ["usd-coin", "bitcoin"] {
        let row = &prices[id];
        for currency in ["usd", "inr", "ngn"] {
            assert!(row.prices.contains_key(currency), "{id} in {currency}");
            assert!(
                row.volumes_24h.contains_key(currency),
                "{id} volume in {currency}"
            );
        }
        let updated = row.last_updated_at.expect("last_updated_at");
        assert!(
            now.abs_diff(updated) < 3_600,
            "updated {updated}, now {now}"
        );
    }
    let usdc = &prices["usd-coin"].prices;
    assert!((usdc["usd"] - 1.0).abs() < 0.05);
    assert!(usdc["inr"] > 50.0 && usdc["ngn"] > usdc["inr"]);
    // The one-currency call reads the same response.
    let one = client
        .simple_price(&["bitcoin"], "usd")
        .await
        .expect("simple price");
    let (single, several) = (one["bitcoin"].price, prices["bitcoin"].prices["usd"]);
    assert!((single / several - 1.0).abs() < 0.02);
}

#[tokio::test]
#[ignore = "spends one call on the keyless public API"]
async fn the_keyless_api_answers_a_client_that_names_itself() {
    // No key at all: the public API refuses a request without a
    // `User-Agent`, which the client always sends.
    let plan = Plan::from_vars(Some("public"), None).expect("public plan");
    let budget = Arc::new(Budget::from_env(plan.kind).expect("budget"));
    let prices = Client::new(plan, budget)
        .expect("client")
        .simple_price(&["bitcoin"], "usd")
        .await
        .expect("the keyless API");
    assert!(prices["bitcoin"].price > 0.0);
    assert!(prices["bitcoin"].last_updated_at.is_some());
}
