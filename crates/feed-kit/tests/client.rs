//! The CoinGecko client against a local mock server.
//!
//! Fixtures (`tests/fixtures`): every `*.sample.json` has the shape of a
//! real response and INVENTED values, because CoinGecko's terms do not
//! allow its data to be stored. The shapes were read from the live API on
//! 9 Dec 2026, and the ignored tests in `tests/live.rs` decode the real
//! responses and assert each lifted field is present.
//! `onchain-without-key-401-2026-12-09.json` is the error the keyless
//! public API answered for an `/onchain/...` path that day.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, Uri};
use feed_kit::budget::Budget;
use feed_kit::client::{
    parse_simple_prices, unix_from_rfc3339, Candle, Client, DerivativeTicker, MarketChart,
    MarketsFilter, Pool, Token, TokenInfo, Trade, USER_AGENT,
};
use feed_kit::plan::Plan;
use serde_json::{json, Value};

const SIMPLE_PRICE: &str = include_str!("fixtures/simple-price.sample.json");
const COINS_MARKETS: &str = include_str!("fixtures/coins-markets.sample.json");
const TRADES_SAMPLE: &str = include_str!("fixtures/onchain-trades.sample.json");
const TOKEN_INFO_SAMPLE: &str = include_str!("fixtures/onchain-token-info.sample.json");
const MARKET_CHART_SAMPLE: &str = include_str!("fixtures/market-chart.sample.json");
const DERIVATIVES_SAMPLE: &str = include_str!("fixtures/derivatives.sample.json");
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
async fn simple_price_decodes_the_sample_response() {
    let (_, base) = Mock::serve(vec![ok(SIMPLE_PRICE)]).await;
    let (client, _) = client(public(), &base);
    let prices = client
        .simple_price(&["sample-stock-token"], "usd")
        .await
        .unwrap();
    assert_eq!(prices.len(), 3);
    let stock = &prices["sample-stock-token"];
    assert_eq!(stock.price, 140.25);
    assert_eq!(stock.volume_24h, Some(4_250_000.5));
    assert_eq!(stock.last_updated_at, Some(1_796_817_590));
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
async fn coins_markets_decodes_the_sample_response() {
    let (mock, base) = Mock::serve(vec![ok(COINS_MARKETS), ok("[]")]).await;
    let (client, _) = client(public(), &base);
    let ids = ["sample-minor", "sample-major"];
    let rows = client
        .coins_markets("usd", MarketsFilter::Ids(&ids), 2, 1)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["sample-major", "sample-minor"]
    );
    let minor = &rows[1];
    assert_eq!(
        (minor.symbol.as_str(), minor.current_price, minor.market_cap),
        ("min", Some(62.5), Some(37_000_000_000.0))
    );
    assert_eq!(minor.total_volume, Some(2_900_000_000.0));
    assert_eq!(
        (minor.circulating_supply, minor.total_supply),
        (Some(592_000_000.25), Some(640_000_000.75))
    );
    assert_eq!(minor.price_change_percentage_24h, Some(2.45902));
    assert_eq!(
        minor.last_updated.as_deref().and_then(unix_from_rfc3339),
        Some(1_796_817_630)
    );
    let call = &mock.calls()[0];
    assert_eq!(call.path, "/api/v3/coins/markets");
    assert!(
        call.query
            .contains(&("ids".into(), "sample-minor,sample-major".into()))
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

fn header<'a>(call: &'a Call, name: &str) -> Vec<&'a str> {
    call.headers
        .iter()
        .filter(|(n, _)| n == name)
        .map(|(_, value)| value.as_str())
        .collect()
}

#[tokio::test]
async fn every_request_names_its_client() {
    let (mock, base) = Mock::serve(vec![ok("{}"), ok("{}")]).await;
    let (client, _) = client(public(), &base);
    client.simple_price(&["a"], "usd").await.unwrap();
    assert!(USER_AGENT.starts_with("feed-kit/"), "{USER_AGENT}");
    assert_eq!(header(&mock.calls()[0], "user-agent"), [USER_AGENT]);

    // A product may name itself instead.
    let client = client.with_header("User-Agent", "bufferd/0.1.0").unwrap();
    client.simple_price(&["a"], "usd").await.unwrap();
    assert_eq!(header(&mock.calls()[1], "user-agent"), ["bufferd/0.1.0"]);
}

#[tokio::test]
async fn a_client_pointed_at_another_api_names_it_in_its_failures() {
    let (_mock, base) = Mock::serve(vec![
        fail(400, "bad mint"),
        ok("not json"),
        fail(503, ""),
        fail(503, ""),
        fail(503, ""),
        fail(503, ""),
    ])
    .await;
    let (client, _) = client(public(), &base);
    let jupiter = client.named("Jupiter");
    let quote = |client: Client| async move {
        format!("{:#}", client.get::<Value>("quote", &[]).await.unwrap_err())
    };
    assert_eq!(quote(jupiter.clone()).await, "Jupiter quote: HTTP 400");
    assert!(quote(jupiter.clone())
        .await
        .starts_with("Jupiter quote: unexpected response"));
    assert_eq!(
        quote(jupiter).await,
        "Jupiter quote: HTTP 503 after 4 attempts"
    );
}

#[tokio::test]
async fn an_added_header_travels_with_every_attempt_and_never_shows_in_an_error() {
    let (mock, base) = Mock::serve(vec![
        fail(500, "token tok-secret refused"),
        ok(r#"{"a": {"usd": 2.0}}"#),
        fail(403, "token tok-secret refused"),
    ])
    .await;
    // A proxy that holds the CoinGecko key: no key here, a service token instead.
    let (client, _) = client(public(), &base);
    let client = client
        .with_header("x-service-token", "tok-secret")
        .unwrap()
        .with_header("x-client", "chitd")
        .unwrap();
    client.simple_price(&["a"], "usd").await.unwrap();
    let error = format!(
        "{:#}",
        client.simple_price(&["a"], "usd").await.unwrap_err()
    );
    assert_eq!(error, "CoinGecko simple/price: HTTP 403");

    let calls = mock.calls();
    assert_eq!(calls.len(), 3, "the retry and the refused call included");
    for call in &calls {
        assert_eq!(header(call, "x-service-token"), ["tok-secret"]);
        assert_eq!(header(call, "x-client"), ["chitd"]);
        assert!(header(call, "x-cg-demo-api-key").is_empty());
        assert!(!format!("{:?}{:?}", call.path, call.query).contains("tok-secret"));
    }

    // The plan's key header is still sent next to an added one.
    let (mock, base) = Mock::serve(vec![ok("{}")]).await;
    let (keyed, _) = self::client(Plan::from_vars(None, Some("CG-demo-key")).unwrap(), &base);
    let keyed = keyed.with_header("x-client", "chitd").unwrap();
    keyed.simple_price(&["a"], "usd").await.unwrap();
    let call = &mock.calls()[0];
    assert_eq!(header(call, "x-cg-demo-api-key"), ["CG-demo-key"]);
    assert_eq!(header(call, "x-client"), ["chitd"]);
}

#[tokio::test]
async fn a_header_that_cannot_be_sent_is_refused_without_echoing_its_value() {
    let (_, base) = Mock::serve(vec![]).await;
    let (client, _) = client(public(), &base);
    let Err(error) = client
        .clone()
        .with_header("x-token", "tok-secret\nx-evil: 1")
    else {
        panic!("a value with a line break was accepted");
    };
    let error = format!("{error:#}");
    assert!(
        error.contains("x-token") && !error.contains("tok-secret"),
        "{error}"
    );
    let Err(error) = client.with_header("not a name", "v") else {
        panic!("a name with spaces was accepted");
    };
    assert!(format!("{error:#}").contains("not a header name"));
}

fn sample(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn resources_decode_from_json_exactly_as_from_a_response() {
    let (_, base) = Mock::serve(vec![ok(POOLS_SAMPLE), ok(TOKENS_SAMPLE), ok(OHLCV_SAMPLE)]).await;
    let (client, _) = client(public(), &base);
    let pools = client
        .onchain_pools_multi("solana", &["P"], &[])
        .await
        .unwrap();
    let tokens = client.onchain_tokens_multi("solana", &["T"]).await.unwrap();
    let candles = client
        .pool_ohlcv("solana", "P", "hour", 1, 2)
        .await
        .unwrap();

    let document = sample(POOLS_SAMPLE);
    assert_eq!(Pool::list_from_json(&document).unwrap(), pools);
    // One resource, bare or wrapped in a document of its own.
    let first = &document["data"][0];
    assert_eq!(Pool::from_json(first).unwrap(), pools[0]);
    assert_eq!(
        Pool::from_json(&json!({ "data": first })).unwrap(),
        pools[0]
    );
    assert_eq!(
        Pool::list_from_json(&json!({ "data": first })).unwrap(),
        pools[..1]
    );
    assert_eq!(
        Pool::list_from_json(&document["data"]).unwrap(),
        pools,
        "a bare array"
    );
    assert_eq!(pools[0].reserve_usd, Some(25_480.12), "and not all empty");

    let document = sample(TOKENS_SAMPLE);
    assert_eq!(Token::list_from_json(&document).unwrap(), tokens);
    assert_eq!(Token::from_json(&document["data"][0]).unwrap(), tokens[0]);
    assert_eq!(tokens[0].symbol.as_deref(), Some("THIN"));

    assert_eq!(
        Candle::list_from_json(&sample(OHLCV_SAMPLE)).unwrap(),
        candles
    );
    assert_eq!(candles.len(), 2);

    // What is not a resource or a document is an error, not an empty value.
    let list = json!({ "data": [first] });
    for bad in [
        json!(null),
        json!("pool"),
        json!(7),
        json!([1, 2]),
        json!({}),
        list,
    ] {
        assert!(Pool::from_json(&bad).is_err(), "{bad}");
        assert!(Trade::from_json(&bad).is_err(), "{bad}");
        assert!(TokenInfo::from_json(&bad).is_err(), "{bad}");
    }
    for bad in [
        json!(null),
        json!({}),
        json!({ "data": null }),
        json!({ "data": [7] }),
    ] {
        assert!(Pool::list_from_json(&bad).is_err(), "{bad}");
        assert!(Token::list_from_json(&bad).is_err(), "{bad}");
        assert!(Trade::list_from_json(&bad).is_err(), "{bad}");
        assert!(Candle::list_from_json(&bad).is_err(), "{bad}");
    }
    assert_eq!(Trade::list_from_json(&json!({ "data": [] })).unwrap(), []);
}

#[tokio::test]
async fn pool_trades_decode() {
    let (mock, base) = Mock::serve(vec![ok(TRADES_SAMPLE), ok(r#"{"data": []}"#)]).await;
    let (client, _) = client(public(), &base);
    let pool = "Pool1111111111111111111111111111111111111";
    let trades = client
        .onchain_pool_trades("solana", pool, &[])
        .await
        .unwrap();
    assert_eq!(
        trades,
        Trade::list_from_json(&sample(TRADES_SAMPLE)).unwrap()
    );
    assert_eq!(trades.len(), 3);

    let sell = &trades[0];
    assert_eq!(sell.kind.as_deref(), Some("sell"));
    assert_eq!(
        (sell.from_token.as_deref(), sell.to_token.as_deref()),
        (
            Some("Thin111111111111111111111111111111111111111"),
            Some("So11111111111111111111111111111111111111112")
        )
    );
    assert_eq!(
        (sell.from_amount, sell.to_amount),
        (Some(5_000_000.0), Some(1.6))
    );
    assert_eq!(
        (sell.price_from_usd, sell.price_to_usd, sell.volume_usd),
        (Some(0.00002), Some(62.5), Some(100.0))
    );
    assert_eq!(sell.block_number, Some(300_000_003));
    assert_eq!(
        sell.block_timestamp.as_deref().and_then(unix_from_rfc3339),
        Some(1_796_817_600)
    );
    assert_eq!(
        sell.tx_from.as_deref(),
        Some("Trader11111111111111111111111111111111111111")
    );
    assert!(sell
        .tx_hash
        .as_deref()
        .is_some_and(|hash| hash.starts_with("SampleTx3")));
    assert_eq!(sell.is_anomalous, Some(false));
    assert_eq!(
        sell.attributes["price_from_in_currency_token"], "0.00000032",
        "untyped fields stay reachable"
    );
    let buy = &trades[1];
    assert_eq!(
        (buy.kind.as_deref(), buy.from_amount, buy.volume_usd),
        (Some("buy"), Some(0.4), Some(25.0))
    );
    assert_eq!(trades[2].is_anomalous, Some(true));

    let call = &mock.calls()[0];
    assert_eq!(
        call.path,
        format!("/api/v3/onchain/networks/solana/pools/{pool}/trades")
    );
    assert!(call.query.is_empty());
    // A pool nobody traded in, and the volume filter.
    let none = client
        .onchain_pool_trades(
            "solana",
            pool,
            &[("trade_volume_in_usd_greater_than", "100")],
        )
        .await
        .unwrap();
    assert!(none.is_empty());
    assert_eq!(
        mock.calls()[1].query,
        [(
            "trade_volume_in_usd_greater_than".to_string(),
            "100".to_string()
        )]
    );
}

#[tokio::test]
async fn token_info_decodes_and_says_what_the_mint_can_do() {
    let (mock, base) = Mock::serve(vec![ok(TOKEN_INFO_SAMPLE), ok(r#"{"data": []}"#)]).await;
    let (client, _) = client(public(), &base);
    let mint = "Thin111111111111111111111111111111111111111";
    let info = client.onchain_token_info("solana", mint).await.unwrap();
    assert_eq!(
        info,
        TokenInfo::from_json(&sample(TOKEN_INFO_SAMPLE)).unwrap()
    );
    assert_eq!(info.address, mint);
    assert_eq!(
        (info.name.as_deref(), info.symbol.as_deref(), info.decimals),
        (Some("Thin Token"), Some("THIN"), Some(6))
    );
    assert_eq!(info.coingecko_coin_id.as_deref(), Some("thin-token"));
    assert!(info
        .image_url
        .as_deref()
        .is_some_and(|url| url.contains("/large/")));
    assert_eq!(info.categories, ["Meme"]);
    assert_eq!((info.gt_score, info.holders), (Some(61.5), Some(1_234)));
    assert_eq!(
        (
            info.mint_authority.as_deref(),
            info.freeze_authority.as_deref()
        ),
        (Some("no"), Some("yes"))
    );
    assert_eq!(
        (info.can_mint(), info.can_freeze()),
        (Some(false), Some(true))
    );
    assert_eq!(info.attributes["is_honeypot"], "unknown");
    assert_eq!(
        mock.calls()[0].path,
        format!("/api/v3/onchain/networks/solana/tokens/{mint}/info")
    );

    // An answer that is neither yes nor no is no answer.
    let mut odd = sample(TOKEN_INFO_SAMPLE);
    odd["data"]["attributes"]["freeze_authority"] = json!("unknown");
    odd["data"]["attributes"]["mint_authority"] = json!(null);
    let odd = TokenInfo::from_json(&odd).unwrap();
    assert_eq!((odd.can_mint(), odd.can_freeze()), (None, None));

    // A response that is not one token is an error naming the path only.
    let error = client.onchain_token_info("solana", mint).await.unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.starts_with(&format!(
            "CoinGecko onchain/networks/solana/tokens/{mint}/info: unexpected response"
        )),
        "{error}"
    );
    assert!(!error.contains("127.0.0.1"), "{error}");
}

#[tokio::test]
async fn market_chart_decodes_and_drops_rows_without_a_number() {
    let (mock, base) = Mock::serve(vec![
        ok(MARKET_CHART_SAMPLE),
        ok(MARKET_CHART_SAMPLE),
        ok(r#"{"prices": []}"#),
    ])
    .await;
    let (client, _) = client(public(), &base);
    let chart = client
        .market_chart("sample-minor", "usd", "30", &[])
        .await
        .unwrap();
    assert_eq!(
        chart,
        MarketChart::from_json(&sample(MARKET_CHART_SAMPLE)).unwrap()
    );
    assert_eq!(chart.prices.len(), 4);
    assert_eq!(chart.prices[1], (1_796_734_800_000.0, 61.5));
    assert_eq!(chart.market_caps.len(), 3, "the null row is dropped");
    assert_eq!(
        chart.total_volumes[1],
        (1_796_734_800_000.0, 2_850_000_000.5)
    );
    // Seconds and closes; the row priced at zero is not a bar.
    assert_eq!(
        chart.bars(),
        (
            vec![1_796_731_200, 1_796_734_800, 1_796_742_000],
            vec![60.0, 61.5, 62.25]
        )
    );
    let call = &mock.calls()[0];
    assert_eq!(call.path, "/api/v3/coins/sample-minor/market_chart");
    assert_eq!(
        call.query,
        [("vs_currency", "usd"), ("days", "30")].map(|(n, v)| (n.to_string(), v.to_string()))
    );

    client
        .market_chart("sample-minor", "usd", "max", &[("interval", "daily")])
        .await
        .unwrap();
    assert_eq!(
        mock.calls()[1].query,
        [
            ("vs_currency", "usd"),
            ("days", "max"),
            ("interval", "daily")
        ]
        .map(|(n, v)| (n.to_string(), v.to_string()))
    );

    let error = client
        .market_chart("sample-minor", "usd", "1", &[])
        .await
        .unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "CoinGecko coins/sample-minor/market_chart: unexpected response: market_chart has no `market_caps`"
    );
}

#[tokio::test]
async fn derivatives_decode_a_page_with_strings_numbers_and_nulls() {
    let (mock, base) = Mock::serve(vec![ok(DERIVATIVES_SAMPLE)]).await;
    let (client, _) = client(public(), &base);
    let tickers = client.derivatives(250, 2).await.unwrap();
    assert_eq!(
        tickers,
        DerivativeTicker::list_from_json(&sample(DERIVATIVES_SAMPLE)).unwrap()
    );
    assert_eq!(tickers.len(), 3);
    let major = &tickers[0];
    assert_eq!(
        (major.market.as_deref(), major.exchange_id.as_deref()),
        (Some("Sample Exchange (Futures)"), Some("sample_futures"))
    );
    assert_eq!(
        (
            major.symbol.as_deref(),
            major.index_id.as_deref(),
            major.coin_id.as_deref()
        ),
        (Some("MAJUSDT"), Some("MAJ"), Some("sample-major"))
    );
    assert_eq!(major.contract_type.as_deref(), Some("perpetual"));
    // The price comes as a string, the rest as numbers.
    assert_eq!((major.price, major.index), (Some(50_010.5), Some(50_000.0)));
    assert_eq!((major.basis, major.spread), (Some(0.021), Some(0.01)));
    assert_eq!(
        (major.funding_rate, major.open_interest, major.volume_24h),
        (Some(0.01), Some(9_000_000_000.0), Some(12_000_000_000.5))
    );
    assert_eq!(
        (major.last_traded_at, major.expired_at),
        (Some(1_796_817_600), None)
    );
    assert_eq!(tickers[1].funding_rate, Some(-0.004));
    // A venue that reports nothing still decodes.
    let thin = &tickers[2];
    assert_eq!(
        (
            thin.price,
            thin.funding_rate,
            thin.open_interest,
            thin.last_traded_at
        ),
        (None, None, None, None)
    );
    assert_eq!(thin.coin_id, None);

    let call = &mock.calls()[0];
    assert_eq!(call.path, "/api/v3/derivatives");
    assert_eq!(
        call.query,
        [("per_page", "250"), ("page", "2")].map(|(n, v)| (n.to_string(), v.to_string()))
    );
    // A dated future: seconds, whether sent as a number or a string.
    let dated: DerivativeTicker =
        serde_json::from_value(json!({ "contract_type": "futures", "expired_at": "1798761600" }))
            .unwrap();
    assert_eq!(dated.expired_at, Some(1_798_761_600));
    assert_eq!(
        (dated.market, dated.price),
        (None, None),
        "missing keys are absent"
    );
}

#[tokio::test]
async fn simple_prices_decode_several_currencies_in_one_call() {
    let (mock, base) = Mock::serve(vec![ok(SIMPLE_PRICE), ok("[]")]).await;
    let (client, _) = client(public(), &base);
    let ids = ["sample-dollar", "thin-token", "unlisted"];
    let prices = client
        .simple_prices(&ids, &["usd", "inr", "ngn"])
        .await
        .unwrap();
    assert_eq!(
        prices,
        parse_simple_prices(&sample(SIMPLE_PRICE), &["usd", "inr", "ngn"]).unwrap()
    );
    assert_eq!(prices.len(), 3);
    let dollar = &prices["sample-dollar"];
    assert_eq!((dollar.prices["usd"], dollar.prices["inr"]), (1.0, 85.0));
    assert!(
        !dollar.prices.contains_key("ngn"),
        "a currency the response lacks"
    );
    assert_eq!(dollar.volumes_24h["inr"], 765_000_000_000.0);
    assert_eq!(dollar.last_updated_at, Some(1_796_817_595));
    assert_eq!(prices["thin-token"].prices["usd"], 0.0000213);

    let call = &mock.calls()[0];
    assert_eq!(call.path, "/api/v3/simple/price");
    let query = |name: &str| {
        call.query
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(query("ids"), Some("sample-dollar,thin-token,unlisted"));
    assert_eq!(query("vs_currencies"), Some("usd,inr,ngn"));
    assert_eq!(query("include_24hr_vol"), Some("true"));
    assert_eq!(query("include_last_updated_at"), Some("true"));

    // Only the currencies asked for, and only ids priced in one of them.
    let raw = json!({
        "a": { "usd": 2.0, "eur": 1.8, "usd_24h_vol": 10.0 },
        "b": { "eur": 3.0 },
        "c": { "usd": 0, "inr": null },
        "d": {}
    });
    let parsed = parse_simple_prices(&raw, &["usd", "inr"]).unwrap();
    assert_eq!(parsed.keys().collect::<Vec<_>>(), ["a"]);
    assert_eq!(parsed["a"].prices.len(), 1);
    assert_eq!(
        (parsed["a"].volumes_24h["usd"], parsed["a"].last_updated_at),
        (10.0, None)
    );

    let error = client.simple_prices(&["a"], &["usd"]).await.unwrap_err();
    assert!(
        format!("{error:#}").starts_with("CoinGecko simple/price: unexpected response"),
        "{error:#}"
    );
}
