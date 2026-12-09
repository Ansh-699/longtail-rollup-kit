//! The CoinGecko client against a local mock server.
//!
//! Fixtures (`tests/fixtures`):
//! * `simple-price-2026-12-02.json`: recorded from `GET /simple/price` on
//!   the keyless public API by Equinox on 2 Dec 2026.
//! * `coins-markets-2026-12-09.json`: recorded from `GET /coins/markets`
//!   on the keyless public API on 9 Dec 2026.
//! * `onchain-without-key-401-2026-12-09.json`: what the keyless public API
//!   answered for an `/onchain/...` path on 9 Dec 2026.
//! * `onchain-*.sample.json`: WRITTEN BY HAND from the documented response
//!   shape, because the onchain endpoints need a key. The real responses
//!   are decoded by the ignored tests in `tests/live.rs`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, Uri};
use feed_kit::budget::Budget;
use feed_kit::client::{unix_from_rfc3339, Client, MarketsFilter};
use feed_kit::plan::Plan;

const SIMPLE_PRICE: &str = include_str!("fixtures/simple-price-2026-12-02.json");
const COINS_MARKETS: &str = include_str!("fixtures/coins-markets-2026-12-09.json");
const NO_KEY_401: &str = include_str!("fixtures/onchain-without-key-401-2026-12-09.json");
const POOLS_SAMPLE: &str = include_str!("fixtures/onchain-pools.sample.json");
const TOKENS_SAMPLE: &str = include_str!("fixtures/onchain-tokens.sample.json");
const OHLCV_SAMPLE: &str = include_str!("fixtures/onchain-ohlcv.sample.json");

struct Reply {
    status: u16,
    retry_after: Option<&'static str>,
    body: String,
}

fn ok(body: &str) -> Reply {
    Reply {
        status: 200,
        retry_after: None,
        body: body.to_string(),
    }
}

fn fail(status: u16, body: &str) -> Reply {
    Reply {
        status,
        retry_after: None,
        body: body.to_string(),
    }
}

#[derive(Clone, Debug)]
struct Call {
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
}

/// A server that answers with the queued replies in order and records
/// every request. It answers 500 once the queue is empty.
#[derive(Clone, Default)]
struct Mock {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Mock {
    async fn serve(replies: Vec<Reply>) -> (Self, String) {
        let mock = Self {
            replies: Arc::new(Mutex::new(replies.into())),
            calls: Arc::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v3", listener.local_addr().unwrap());
        let state = mock.clone();
        let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let state = state.clone();
            async move {
                let query = uri
                    .query()
                    .unwrap_or_default()
                    .split('&')
                    .filter(|pair| !pair.is_empty())
                    .map(|pair| {
                        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                        (name.to_string(), value.replace("%2C", ","))
                    });
                state.calls.lock().unwrap().push(Call {
                    path: uri.path().to_string(),
                    query: query.collect(),
                    headers: headers
                        .iter()
                        .map(|(name, value)| {
                            (
                                name.to_string(),
                                value.to_str().unwrap_or_default().to_string(),
                            )
                        })
                        .collect(),
                });
                let reply = state
                    .replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(fail(500, "no more replies"));
                let mut response =
                    axum::response::Response::new(axum::body::Body::from(reply.body));
                *response.status_mut() = StatusCode::from_u16(reply.status).unwrap();
                response
                    .headers_mut()
                    .insert("content-type", "application/json".parse().unwrap());
                if let Some(seconds) = reply.retry_after {
                    response
                        .headers_mut()
                        .insert("retry-after", seconds.parse().unwrap());
                }
                response
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (mock, base)
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

/// A client on `plan` pointed at the mock, with a generous budget and a
/// sleep that records the waits instead of sleeping.
fn client(plan: Plan, base: &str) -> (Client, Arc<Mutex<Vec<Duration>>>) {
    let waits = Arc::new(Mutex::new(vec![]));
    let recorded = waits.clone();
    let client = Client::new(
        plan.with_base(base),
        Arc::new(Budget::new(60_000, 1_000_000)),
    )
    .unwrap()
    .with_sleep(move |wait| {
        recorded.lock().unwrap().push(wait);
        Box::pin(async {})
    });
    (client, waits)
}

fn public() -> Plan {
    Plan::from_vars(None, None).unwrap()
}

#[tokio::test]
async fn each_plan_sends_its_key_in_its_header_and_nowhere_else() {
    for (plan, key, header) in [
        (public(), None, None),
        (
            Plan::from_vars(None, Some("CG-demo-key")).unwrap(),
            Some("CG-demo-key"),
            Some("x-cg-demo-api-key"),
        ),
        (
            Plan::from_vars(Some("pro"), Some("CG-pro-key")).unwrap(),
            Some("CG-pro-key"),
            Some("x-cg-pro-api-key"),
        ),
    ] {
        let (mock, base) = Mock::serve(vec![ok(r#"{"a": {"usd": 1.5}}"#)]).await;
        let (client, _) = client(plan, &base);
        let prices = client.simple_price(&["a", "b"], "usd").await.unwrap();
        assert_eq!(prices.len(), 1);
        assert_eq!(prices["a"].price, 1.5);

        let calls = mock.calls();
        assert_eq!(calls.len(), 1, "one batched call");
        let call = &calls[0];
        assert_eq!(call.path, "/api/v3/simple/price");
        let query = |name: &str| {
            call.query
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(query("ids"), Some("a,b"));
        assert_eq!(query("vs_currencies"), Some("usd"));
        assert_eq!(query("include_24hr_vol"), Some("true"));
        assert_eq!(query("include_last_updated_at"), Some("true"));
        let key_headers: Vec<_> = call
            .headers
            .iter()
            .filter(|(name, _)| name.starts_with("x-cg-"))
            .collect();
        match header {
            Some(name) => assert_eq!(key_headers, [&(name.to_string(), key.unwrap().to_string())]),
            None => assert!(key_headers.is_empty()),
        }
        assert!(
            !format!("{:?}{:?}", call.path, call.query).contains("CG-"),
            "the key never goes in the URL"
        );
    }
}

#[tokio::test]
async fn simple_price_decodes_the_recorded_response() {
    let (_, base) = Mock::serve(vec![ok(SIMPLE_PRICE)]).await;
    let (client, _) = client(public(), &base);
    let prices = client
        .simple_price(&["spacex-xstocks"], "usd")
        .await
        .unwrap();
    assert_eq!(prices.len(), 25);
    let spacex = &prices["spacex-xstocks"];
    assert_eq!(spacex.price, 139.68);
    assert_eq!(spacex.volume_24h, Some(4_330_949.033541872));
    assert_eq!(spacex.last_updated_at, Some(1_796_239_910));
}

#[tokio::test]
async fn rows_without_a_usable_price_are_left_out() {
    let body = r#"{"priced": {"usd": 2.0}, "unknown": {}, "zero": {"usd": 0}, "other": {"eur": 3.0}, "null": {"usd": null}}"#;
    let (_, base) = Mock::serve(vec![ok(body)]).await;
    let (client, _) = client(public(), &base);
    let prices = client.simple_price(&["priced"], "usd").await.unwrap();
    assert_eq!(prices.keys().collect::<Vec<_>>(), ["priced"]);
    assert_eq!(
        (
            prices["priced"].volume_24h,
            prices["priced"].last_updated_at
        ),
        (None, None)
    );
}

#[tokio::test]
async fn coins_markets_decodes_the_recorded_response() {
    let (mock, base) = Mock::serve(vec![ok(COINS_MARKETS), ok("[]")]).await;
    let (client, _) = client(public(), &base);
    let rows = client
        .coins_markets("usd", MarketsFilter::Ids(&["solana", "bitcoin"]), 2, 1)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["bitcoin", "solana"]
    );
    let sol = &rows[1];
    assert_eq!(
        (sol.symbol.as_str(), sol.current_price, sol.market_cap),
        ("sol", Some(61.64), Some(36_623_293_165.0))
    );
    assert_eq!(sol.total_volume, Some(2_892_224_821.0));
    assert_eq!(
        sol.last_updated.as_deref().and_then(unix_from_rfc3339),
        Some(1_796_820_109)
    );
    let call = &mock.calls()[0];
    assert_eq!(call.path, "/api/v3/coins/markets");
    assert!(
        call.query
            .contains(&("ids".into(), "solana,bitcoin".into()))
            && call.query.contains(&("per_page".into(), "2".into()))
    );

    client
        .coins_markets(
            "usd",
            MarketsFilter::Category("artificial-intelligence"),
            250,
            3,
        )
        .await
        .unwrap();
    let call = &mock.calls()[1];
    assert!(
        call.query
            .contains(&("category".into(), "artificial-intelligence".into()))
            && call.query.contains(&("page".into(), "3".into()))
    );
    assert!(!call.query.iter().any(|(name, _)| name == "ids"));
}

#[tokio::test]
async fn rate_limits_and_server_errors_are_retried_honouring_retry_after() {
    let (mock, base) = Mock::serve(vec![
        Reply {
            status: 429,
            retry_after: Some("7"),
            body: "slow down".into(),
        },
        fail(503, "oops"),
        ok(r#"{"a": {"usd": 2.0}}"#),
    ])
    .await;
    let (client, waits) = client(public(), &base);
    let prices = client.simple_price(&["a"], "usd").await.unwrap();
    assert_eq!(prices["a"].price, 2.0);
    assert_eq!(mock.calls().len(), 3);
    // Retry-After wins over the backoff; the second wait is the backoff's second step.
    assert_eq!(
        *waits.lock().unwrap(),
        [Duration::from_secs(7), Duration::from_secs(2)]
    );
}

#[tokio::test]
async fn it_gives_up_after_three_retries() {
    let (mock, base) = Mock::serve((0..6).map(|_| fail(500, "down")).collect()).await;
    let (client, waits) = client(public(), &base);
    let error = client
        .simple_price(&["a"], "usd")
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "CoinGecko simple/price: HTTP 500 after 4 attempts");
    assert_eq!(mock.calls().len(), 4);
    assert_eq!(*waits.lock().unwrap(), [1, 2, 4].map(Duration::from_secs));
}

#[tokio::test]
async fn a_refused_key_is_not_retried_and_never_shows_in_the_error() {
    let (mock, base) = Mock::serve(vec![fail(401, "bad key CG-secret-key"), ok("{}")]).await;
    let (client, waits) = client(
        Plan::from_vars(Some("pro"), Some("CG-secret-key")).unwrap(),
        &base,
    );
    let error = format!(
        "{:#}",
        client.simple_price(&["a"], "usd").await.unwrap_err()
    );
    assert_eq!(error, "CoinGecko simple/price: HTTP 401");
    assert!(!error.contains("CG-secret-key"));
    assert_eq!(mock.calls().len(), 1);
    assert!(waits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn onchain_endpoints_refuse_a_keyless_client_as_recorded() {
    let (mock, base) = Mock::serve(vec![fail(401, NO_KEY_401)]).await;
    let (client, _) = client(public(), &base);
    let token = "So11111111111111111111111111111111111111112";
    let error = client
        .onchain_token_pools("solana", token, 1, &[])
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        format!("CoinGecko onchain/networks/solana/tokens/{token}/pools: HTTP 401")
    );
    assert_eq!(mock.calls().len(), 1);
}

#[tokio::test]
async fn network_errors_are_retried_and_do_not_leak_the_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/proxy/SECRET-TOKEN",
        listener.local_addr().unwrap()
    );
    drop(listener); // nothing listens: every request fails
    let (client, waits) = client(public(), &base);
    let error = format!(
        "{:#}",
        client.simple_price(&["a"], "usd").await.unwrap_err()
    );
    assert_eq!(
        error,
        "CoinGecko simple/price: network error after 4 attempts"
    );
    assert!(!error.contains("SECRET-TOKEN") && !error.contains("127.0.0.1"));
    assert_eq!(waits.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_response_of_the_wrong_shape_is_an_error_without_the_url() {
    let (_, base) = Mock::serve(vec![ok(r#"{"status": {"error_code": 429}}"#)]).await;
    let (client, _) = client(public(), &base);
    let error = format!(
        "{:#}",
        client
            .coins_markets("usd", MarketsFilter::Ids(&["solana"]), 1, 1)
            .await
            .unwrap_err()
    );
    assert!(
        error.starts_with("CoinGecko coins/markets: unexpected response"),
        "{error}"
    );
    assert!(!error.contains("127.0.0.1"), "{error}");
}

#[tokio::test]
async fn every_attempt_is_taken_from_the_budget() {
    let (mock, base) = Mock::serve(vec![
        fail(500, "down"),
        ok(r#"{"a": {"usd": 2.0}}"#),
        ok("{}"),
    ])
    .await;
    let budget = Arc::new(Budget::new(60_000, 2));
    let client = Client::new(public().with_base(&base), budget.clone())
        .unwrap()
        .with_sleep(|_| Box::pin(async {}));
    // One call that needed a retry spends two of the month's two requests.
    client.simple_price(&["a"], "usd").await.unwrap();
    let error = client
        .simple_price(&["a"], "usd")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("monthly budget of 2"), "{error}");
    assert_eq!(
        mock.calls().len(),
        2,
        "the refused call never reached the server"
    );
    let status = budget.status();
    assert_eq!((status.used_this_month, status.refused), (2, 1));
}

#[tokio::test]
async fn onchain_samples_decode() {
    let (mock, base) = Mock::serve(vec![
        ok(POOLS_SAMPLE),
        ok(POOLS_SAMPLE),
        ok(TOKENS_SAMPLE),
        ok(OHLCV_SAMPLE),
    ])
    .await;
    let (client, _) = client(Plan::from_vars(Some("pro"), Some("CG-key")).unwrap(), &base);

    let pools = client
        .onchain_pools_multi(
            "solana",
            &[
                "Pool1111111111111111111111111111111111111",
                "Pool2222222222222222222222222222222222222",
            ],
            &[("include_composition", "true")],
        )
        .await
        .unwrap();
    assert_eq!(pools.len(), 2);
    let pool = &pools[0];
    assert_eq!(pool.address, "Pool1111111111111111111111111111111111111");
    assert_eq!(pool.name.as_deref(), Some("THIN / SOL"));
    assert_eq!(pool.dex.as_deref(), Some("raydium"));
    assert_eq!(
        pool.base_token.as_deref(),
        Some("Thin111111111111111111111111111111111111111")
    );
    assert_eq!(
        pool.quote_token.as_deref(),
        Some("So11111111111111111111111111111111111111112")
    );
    assert_eq!(
        pool.created_at.as_deref().and_then(unix_from_rfc3339),
        Some(1_793_521_800)
    );
    assert_eq!(
        (pool.base_price_usd, pool.quote_price_usd),
        (Some(0.0000213), Some(61.64))
    );
    assert_eq!(
        (
            pool.reserve_usd,
            pool.quote_liquidity_usd,
            pool.base_liquidity_usd
        ),
        (Some(25_480.12), Some(12_690.10), Some(12_790.02))
    );
    assert_eq!(
        (pool.fdv_usd, pool.market_cap_usd, pool.volume_usd_h24),
        (Some(21_300.0), None, Some(4_310.77))
    );
    assert_eq!(
        pool.attributes["transactions"]["h24"]["sells"], 37,
        "untyped fields stay reachable"
    );
    // A pool with nulls and no relationships still decodes.
    let bare = &pools[1];
    assert_eq!(
        (bare.base_price_usd, bare.quote_price_usd, bare.reserve_usd),
        (None, Some(1.0), Some(0.0))
    );
    assert_eq!(
        (
            bare.dex.as_deref(),
            bare.created_at.as_deref(),
            bare.volume_usd_h24
        ),
        (None, None, None)
    );
    let call = &mock.calls()[0];
    assert_eq!(call.path, "/api/v3/onchain/networks/solana/pools/multi/Pool1111111111111111111111111111111111111,Pool2222222222222222222222222222222222222");
    assert_eq!(
        call.query,
        [("include_composition".to_string(), "true".to_string())]
    );

    client
        .onchain_token_pools(
            "solana",
            "Thin111111111111111111111111111111111111111",
            2,
            &[],
        )
        .await
        .unwrap();
    let call = &mock.calls()[1];
    assert_eq!(
        call.path,
        "/api/v3/onchain/networks/solana/tokens/Thin111111111111111111111111111111111111111/pools"
    );
    assert_eq!(call.query, [("page".to_string(), "2".to_string())]);

    let tokens = client
        .onchain_tokens_multi("solana", &["Thin111111111111111111111111111111111111111"])
        .await
        .unwrap();
    let token = &tokens[0];
    assert_eq!(
        (
            token.symbol.as_deref(),
            token.decimals,
            token.coingecko_coin_id.as_deref()
        ),
        (Some("THIN"), Some(6), Some("thin-token"))
    );
    assert_eq!(
        (
            token.price_usd,
            token.total_reserve_usd,
            token.market_cap_usd
        ),
        (Some(0.0000213), Some(25_480.12), None)
    );
    assert_eq!(
        token.top_pools,
        [
            "Pool1111111111111111111111111111111111111",
            "Pool2222222222222222222222222222222222222"
        ]
    );

    let candles = client
        .pool_ohlcv(
            "solana",
            "Pool1111111111111111111111111111111111111",
            "hour",
            1,
            2,
        )
        .await
        .unwrap();
    assert_eq!(candles.len(), 2);
    assert_eq!(
        (
            candles[0].time,
            candles[0].open,
            candles[0].close,
            candles[0].volume
        ),
        (1_796_817_600, 0.0000213, 0.0000211, 310.25)
    );
    let call = &mock.calls()[3];
    assert_eq!(call.path, "/api/v3/onchain/networks/solana/pools/Pool1111111111111111111111111111111111111/ohlcv/hour");
    assert!(
        call.query.contains(&("aggregate".into(), "1".into()))
            && call.query.contains(&("limit".into(), "2".into()))
    );
}
