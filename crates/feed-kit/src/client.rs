//! CoinGecko REST client, a Rust port of Equinox's `coingecko.ts`: one
//! `get` with a 15 s timeout that retries 429, 5xx and network errors with
//! exponential backoff (honouring `Retry-After`), plus typed calls for the
//! endpoints the products use.
//!
//! Every attempt is taken from the [`Budget`]. Errors name the path and the
//! status, never the URL, the response body or the key.
//!
//! Every decoder is checked against the live API by the ignored tests in
//! `tests/live.rs`, which assert that each lifted field is present. The
//! fixtures in `tests/fixtures` have the API's shape and invented values:
//! CoinGecko's terms do not allow its data to be stored.
//!
//! Each resource also decodes from JSON without a request (`from_json`,
//! `list_from_json`), for a product's own fixtures or a proxy's response.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use reqwest::header::{HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::budget::Budget;
use crate::plan::Plan;

const TIMEOUT: Duration = Duration::from_secs(15);
const RETRIES: u32 = 3;
const BACKOFF: Duration = Duration::from_secs(1);
/// What every request names itself as. The keyless API answers 403 to a
/// request with no `User-Agent`.
pub const USER_AGENT: &str = concat!("feed-kit/", env!("CARGO_PKG_VERSION"));

type Sleep = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    plan: Plan,
    budget: Arc<Budget>,
    sleep: Sleep,
    /// Sent with every request, after the plan's own header.
    headers: Vec<(HeaderName, HeaderValue)>,
    /// What failures call the API: "CoinGecko" unless [`Client::named`].
    name: String,
}

impl Client {
    pub fn new(plan: Plan, budget: Arc<Budget>) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent(USER_AGENT)
                .build()?,
            plan,
            budget,
            sleep: Arc::new(|wait| Box::pin(tokio::time::sleep(wait))),
            headers: vec![],
            name: "CoinGecko".to_string(),
        })
    }

    /// Names the API in every failure: a client pointed at another API with
    /// [`Plan::with_base`] (Jupiter's quotes) says so, where its errors
    /// would otherwise read "CoinGecko quote: HTTP 400".
    pub fn named(mut self, name: &str) -> Self {
        self.name = name.to_string();
        self
    }

    /// Adds a header to every request: the service token of a proxy that
    /// holds the key (point the plan at it with [`Plan::with_base`]), or
    /// another `User-Agent`. Like the key, the value never reaches an error
    /// or a log.
    pub fn with_header(mut self, name: &str, value: &str) -> Result<Self> {
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| anyhow!("{name:?} is not a header name"))?;
        // The value is not echoed: it may be a secret.
        let mut value = HeaderValue::from_str(value)
            .map_err(|_| anyhow!("the value given for {header} cannot be sent as a header"))?;
        value.set_sensitive(true);
        self.headers.push((header, value));
        Ok(self)
    }

    /// Replaces the wait between retries; tests record the waits instead of
    /// sleeping.
    pub fn with_sleep(
        mut self,
        sleep: impl Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
    ) -> Self {
        self.sleep = Arc::new(sleep);
        self
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// `GET <base><path>?<query>` decoded as `T`. `path` has no leading
    /// slash. A 4xx other than 429 fails at once; 429, 5xx and network
    /// errors are tried again up to three times.
    pub async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T> {
        let url = format!("{}{}", self.plan.base, path.trim_start_matches('/'));
        for attempt in 0.. {
            self.budget.acquire().await?;
            let mut request = self
                .http
                .get(&url)
                .query(query)
                .header("accept", "application/json");
            if let Some((name, key)) = self.plan.header() {
                request = request.header(name, key);
            }
            for (name, value) in &self.headers {
                request = request.header(name.clone(), value.clone());
            }
            let mut wait = BACKOFF * 2u32.pow(attempt);
            // `without_url`: a proxy base or a future keyed URL must not reach a log.
            let failure = match request.send().await.map_err(reqwest::Error::without_url) {
                Ok(response) if response.status().is_success() => {
                    return response
                        .json::<T>()
                        .await
                        .map_err(reqwest::Error::without_url)
                        .map_err(|error| {
                            self.failed(path, &format!("unexpected response: {error}"))
                        });
                }
                Ok(response) => {
                    let status = response.status();
                    if status.as_u16() != 429 && !status.is_server_error() {
                        // The body is dropped: an error page can echo the key.
                        return Err(self.failed(path, &format!("HTTP {}", status.as_u16())));
                    }
                    let after = response
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    if let Some(seconds) = after.filter(|s| *s > 0) {
                        wait = Duration::from_secs(seconds);
                    }
                    format!("HTTP {}", status.as_u16())
                }
                Err(error) if error.is_timeout() => "timed out".to_string(),
                Err(_) => "network error".to_string(),
            };
            if attempt >= RETRIES {
                let attempts = attempt + 1;
                return Err(self.failed(path, &format!("{failure} after {attempts} attempts")));
            }
            (self.sleep)(wait).await;
        }
        unreachable!("the loop returns or bails")
    }

    /// `/simple/price`: price, 24 h volume and last update of each id in
    /// `vs` (for example `"usd"`). Ids CoinGecko does not price are left out.
    pub async fn simple_price(
        &self,
        ids: &[&str],
        vs: &str,
    ) -> Result<HashMap<String, SimplePrice>> {
        let ids = ids.join(",");
        let raw: HashMap<String, HashMap<String, Value>> = self
            .get(
                "simple/price",
                &[
                    ("ids", &ids),
                    ("vs_currencies", vs),
                    ("include_24hr_vol", "true"),
                    ("include_last_updated_at", "true"),
                ],
            )
            .await?;
        Ok(parse_simple_price(raw, vs))
    }

    /// `/coins/markets` for explicit ids or for a category, one page of at
    /// most 250 rows ordered by market cap.
    pub async fn coins_markets(
        &self,
        vs: &str,
        filter: MarketsFilter<'_>,
        per_page: u32,
        page: u32,
    ) -> Result<Vec<CoinMarket>> {
        let (per_page, page) = (per_page.to_string(), page.to_string());
        let ids;
        let mut query = vec![
            ("vs_currency", vs),
            ("order", "market_cap_desc"),
            ("per_page", per_page.as_str()),
            ("page", page.as_str()),
        ];
        match filter {
            MarketsFilter::Ids(list) => {
                ids = list.join(",");
                query.push(("ids", ids.as_str()));
            }
            MarketsFilter::Category(category) => query.push(("category", category)),
        }
        self.get("coins/markets", &query).await
    }

    /// `/onchain/networks/{network}/pools/multi/{addresses}` (at most 30
    /// addresses a call). `extra` adds query parameters such as
    /// `("include_composition", "true")`.
    pub async fn onchain_pools_multi(
        &self,
        network: &str,
        addresses: &[&str],
        extra: &[(&str, &str)],
    ) -> Result<Vec<Pool>> {
        let path = format!(
            "onchain/networks/{network}/pools/multi/{}",
            addresses.join(",")
        );
        let document: Document<Vec<Resource>> = self.get(&path, extra).await?;
        Ok(document.data.into_iter().map(Pool::from).collect())
    }

    /// `/onchain/networks/{network}/tokens/{token}/pools`: the token's top
    /// pools, 20 a page.
    pub async fn onchain_token_pools(
        &self,
        network: &str,
        token: &str,
        page: u32,
        extra: &[(&str, &str)],
    ) -> Result<Vec<Pool>> {
        let path = format!("onchain/networks/{network}/tokens/{token}/pools");
        let page = page.to_string();
        let mut query = vec![("page", page.as_str())];
        query.extend_from_slice(extra);
        let document: Document<Vec<Resource>> = self.get(&path, &query).await?;
        Ok(document.data.into_iter().map(Pool::from).collect())
    }

    /// `/onchain/networks/{network}/tokens/multi/{addresses}` (at most 30
    /// addresses a call).
    pub async fn onchain_tokens_multi(
        &self,
        network: &str,
        addresses: &[&str],
    ) -> Result<Vec<Token>> {
        let path = format!(
            "onchain/networks/{network}/tokens/multi/{}",
            addresses.join(",")
        );
        let document: Document<Vec<Resource>> = self.get(&path, &[]).await?;
        Ok(document.data.into_iter().map(Token::from).collect())
    }

    /// `/onchain/networks/{network}/pools/{pool}/ohlcv/{timeframe}`:
    /// `timeframe` is `day`, `hour` or `minute`, `aggregate` the number of
    /// those per candle. Newest first, as the API returns them.
    pub async fn pool_ohlcv(
        &self,
        network: &str,
        pool: &str,
        timeframe: &str,
        aggregate: u32,
        limit: u32,
    ) -> Result<Vec<Candle>> {
        let path = format!("onchain/networks/{network}/pools/{pool}/ohlcv/{timeframe}");
        let (aggregate, limit) = (aggregate.to_string(), limit.to_string());
        let document: Value = self
            .get(
                &path,
                &[
                    ("aggregate", &aggregate),
                    ("limit", &limit),
                    ("currency", "usd"),
                ],
            )
            .await?;
        Candle::list_from_json(&document)
            .map_err(|error| self.failed(&path, &format!("unexpected candles: {error}")))
    }

    /// `/simple/price` in several currencies at once (`&["usd", "inr"]`),
    /// with 24 h volumes and the last update. Ids CoinGecko prices in none
    /// of them are left out.
    pub async fn simple_prices(
        &self,
        ids: &[&str],
        vs: &[&str],
    ) -> Result<HashMap<String, SimplePrices>> {
        let (ids, currencies) = (ids.join(","), vs.join(","));
        let raw: Value = self
            .get(
                "simple/price",
                &[
                    ("ids", &ids),
                    ("vs_currencies", &currencies),
                    ("include_24hr_vol", "true"),
                    ("include_last_updated_at", "true"),
                ],
            )
            .await?;
        self.shaped("simple/price", parse_simple_prices(&raw, vs))
    }

    /// `/onchain/networks/{network}/pools/{pool}/trades`: the pool's last
    /// trades of the past 24 hours, at most 300, newest first. `extra` adds
    /// query parameters such as `("trade_volume_in_usd_greater_than",
    /// "100")`.
    pub async fn onchain_pool_trades(
        &self,
        network: &str,
        pool: &str,
        extra: &[(&str, &str)],
    ) -> Result<Vec<Trade>> {
        let path = format!("onchain/networks/{network}/pools/{pool}/trades");
        let document: Value = self.get(&path, extra).await?;
        self.shaped(&path, Trade::list_from_json(&document))
    }

    /// `/onchain/networks/{network}/tokens/{token}/info`: what the token
    /// is, rather than what it trades at.
    pub async fn onchain_token_info(&self, network: &str, token: &str) -> Result<TokenInfo> {
        let path = format!("onchain/networks/{network}/tokens/{token}/info");
        let document: Value = self.get(&path, &[]).await?;
        self.shaped(&path, TokenInfo::from_json(&document))
    }

    /// `/coins/{id}/market_chart`: price, market cap and volume history of
    /// the last `days` days (`"1"`, `"30"`, `"max"`). CoinGecko picks the
    /// spacing from the range (5 minutes, hourly, daily) unless `extra`
    /// says `("interval", "daily")`.
    pub async fn market_chart(
        &self,
        id: &str,
        vs: &str,
        days: &str,
        extra: &[(&str, &str)],
    ) -> Result<MarketChart> {
        let path = format!("coins/{id}/market_chart");
        let mut query = vec![("vs_currency", vs), ("days", days)];
        query.extend_from_slice(extra);
        let document: Value = self.get(&path, &query).await?;
        self.shaped(&path, MarketChart::from_json(&document))
    }

    /// `/derivatives`: one page of the derivatives tickers CoinGecko lists,
    /// perpetuals and dated futures of all venues. The API sends 100 rows a
    /// page unless asked; it accepted `per_page` 250 and refused 1,000 (9 Dec
    /// 2026), and that day the first 250 rows were all perpetuals. A caller
    /// that wants an asset's whole market reads pages until one comes back
    /// short.
    pub async fn derivatives(&self, per_page: u32, page: u32) -> Result<Vec<DerivativeTicker>> {
        let (per_page, page) = (per_page.to_string(), page.to_string());
        self.get("derivatives", &[("per_page", &per_page), ("page", &page)])
            .await
    }
}

impl Client {
    /// `<name> <path>: <what>`.
    fn failed(&self, path: &str, what: &str) -> anyhow::Error {
        anyhow!("{} {path}: {what}", self.name)
    }

    /// An error of a decoder as an error of the call it decoded for.
    fn shaped<T>(&self, path: &str, decoded: Result<T>) -> Result<T> {
        decoded.map_err(|error| self.failed(path, &format!("unexpected response: {error}")))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SimplePrice {
    pub price: f64,
    pub volume_24h: Option<f64>,
    /// Unix seconds of CoinGecko's last update of this price.
    pub last_updated_at: Option<u64>,
}

/// The rows of a `/simple/price` response that carry a positive price in `vs`.
pub fn parse_simple_price(
    raw: HashMap<String, HashMap<String, Value>>,
    vs: &str,
) -> HashMap<String, SimplePrice> {
    let volume_key = format!("{vs}_24h_vol");
    raw.into_iter()
        .filter_map(|(id, row)| {
            let price = row
                .get(vs)
                .and_then(Value::as_f64)
                .filter(|p| p.is_finite() && *p > 0.0)?;
            Some((
                id,
                SimplePrice {
                    price,
                    volume_24h: row.get(&volume_key).and_then(Value::as_f64),
                    last_updated_at: row.get("last_updated_at").and_then(Value::as_u64),
                },
            ))
        })
        .collect()
}

/// One id of a `/simple/price` response asked for in several currencies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SimplePrices {
    /// Price by currency (`"usd"`), for the currencies it is positive in.
    pub prices: HashMap<String, f64>,
    /// 24 h volume by currency.
    pub volumes_24h: HashMap<String, f64>,
    /// Unix seconds of CoinGecko's last update of these prices.
    pub last_updated_at: Option<u64>,
}

/// The rows of a `/simple/price` response that carry a positive price in at
/// least one of `vs`.
pub fn parse_simple_prices(raw: &Value, vs: &[&str]) -> Result<HashMap<String, SimplePrices>> {
    let rows = raw
        .as_object()
        .ok_or_else(|| anyhow!("simple/price is an object of ids"))?;
    let mut out = HashMap::new();
    for (id, row) in rows {
        let positive = |value: &Value| value.as_f64().filter(|n| n.is_finite() && *n > 0.0);
        let mut entry = SimplePrices {
            last_updated_at: row["last_updated_at"].as_u64(),
            ..SimplePrices::default()
        };
        for currency in vs {
            if let Some(price) = positive(&row[*currency]) {
                entry.prices.insert(currency.to_string(), price);
            }
            if let Some(volume) = row[format!("{currency}_24h_vol")].as_f64() {
                entry.volumes_24h.insert(currency.to_string(), volume);
            }
        }
        if !entry.prices.is_empty() {
            out.insert(id.clone(), entry);
        }
    }
    Ok(out)
}

pub enum MarketsFilter<'a> {
    Ids(&'a [&'a str]),
    Category(&'a str),
}

/// One row of `/coins/markets`. Thin tokens come back with nulls, so every
/// number is optional.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CoinMarket {
    pub id: String,
    pub symbol: String,
    pub name: String,
    pub current_price: Option<f64>,
    pub market_cap: Option<f64>,
    pub fully_diluted_valuation: Option<f64>,
    pub total_volume: Option<f64>,
    pub circulating_supply: Option<f64>,
    pub total_supply: Option<f64>,
    pub price_change_percentage_24h: Option<f64>,
    /// RFC 3339; see [`unix_from_rfc3339`].
    pub last_updated: Option<String>,
}

#[derive(Deserialize)]
struct Document<T> {
    data: T,
}

/// A JSON:API resource of the onchain endpoints.
#[derive(Deserialize)]
struct Resource {
    #[serde(default)]
    id: String,
    #[serde(default)]
    attributes: Value,
    #[serde(default)]
    relationships: Value,
}

/// One resource: `{ id, attributes, relationships }`, bare or as the
/// `data` of a document. Anything without `attributes` is refused, so a
/// wrong shape is an error and not a value with every field empty.
fn resource(value: &Value) -> Result<Resource> {
    let value = value.get("data").unwrap_or(value);
    if !value["attributes"].is_object() {
        bail!("a resource is a JSON object with `attributes`");
    }
    Ok(serde_json::from_value(value.clone())?)
}

/// The resources of a document: `{ "data": [..] }`, `{ "data": {..} }` or
/// a bare array.
fn resources(document: &Value) -> Result<Vec<Resource>> {
    match (document, &document["data"]) {
        (Value::Array(rows), _) | (_, Value::Array(rows)) => rows.iter().map(resource).collect(),
        (_, one @ Value::Object(_)) => Ok(vec![resource(one)?]),
        _ => bail!("the document has no `data`"),
    }
}

/// A number the onchain API sends as a string, a number or null.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
    .filter(|n: &f64| n.is_finite())
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

/// `relationships.<name>.data.id`, without the `<network>_` prefix.
fn related(relationships: &Value, name: &str) -> Option<String> {
    let id = relationships[name]["data"]["id"].as_str()?;
    Some(id.split_once('_').map_or(id, |(_, rest)| rest).to_string())
}

/// A liquidity pool as the onchain endpoints describe it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pool {
    pub address: String,
    pub name: Option<String>,
    pub dex: Option<String>,
    /// Token addresses.
    pub base_token: Option<String>,
    pub quote_token: Option<String>,
    /// RFC 3339; see [`unix_from_rfc3339`].
    pub created_at: Option<String>,
    pub base_price_usd: Option<f64>,
    pub quote_price_usd: Option<f64>,
    /// Both sides together.
    pub reserve_usd: Option<f64>,
    /// Each side on its own; only with `include_composition=true`.
    pub base_liquidity_usd: Option<f64>,
    pub quote_liquidity_usd: Option<f64>,
    pub fdv_usd: Option<f64>,
    pub market_cap_usd: Option<f64>,
    pub volume_usd_h24: Option<f64>,
    /// Everything the API sent, for fields not lifted out above.
    pub attributes: Value,
}

impl Pool {
    /// One pool from its JSON resource, without a request.
    pub fn from_json(value: &Value) -> Result<Self> {
        resource(value).map(Self::from)
    }

    /// The pools of a response document.
    pub fn list_from_json(document: &Value) -> Result<Vec<Self>> {
        Ok(resources(document)?.into_iter().map(Self::from).collect())
    }
}

impl From<Resource> for Pool {
    fn from(resource: Resource) -> Self {
        let a = &resource.attributes;
        Self {
            address: text(&a["address"]).unwrap_or_else(|| {
                resource
                    .id
                    .split_once('_')
                    .map_or(resource.id.as_str(), |(_, rest)| rest)
                    .to_string()
            }),
            name: text(&a["name"]),
            dex: related(&resource.relationships, "dex"),
            base_token: related(&resource.relationships, "base_token"),
            quote_token: related(&resource.relationships, "quote_token"),
            created_at: text(&a["pool_created_at"]),
            base_price_usd: number(&a["base_token_price_usd"]),
            quote_price_usd: number(&a["quote_token_price_usd"]),
            reserve_usd: number(&a["reserve_in_usd"]),
            base_liquidity_usd: number(&a["base_token_liquidity_usd"]),
            quote_liquidity_usd: number(&a["quote_token_liquidity_usd"]),
            fdv_usd: number(&a["fdv_usd"]),
            market_cap_usd: number(&a["market_cap_usd"]),
            volume_usd_h24: number(&a["volume_usd"]["h24"]),
            attributes: resource.attributes,
        }
    }
}

/// A token as the onchain endpoints describe it.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub address: String,
    pub name: Option<String>,
    pub symbol: Option<String>,
    pub decimals: Option<u32>,
    /// CoinGecko's coin id, when the token is listed there.
    pub coingecko_coin_id: Option<String>,
    pub price_usd: Option<f64>,
    pub fdv_usd: Option<f64>,
    pub market_cap_usd: Option<f64>,
    pub total_reserve_usd: Option<f64>,
    pub volume_usd_h24: Option<f64>,
    /// Addresses of the token's top pools.
    pub top_pools: Vec<String>,
    pub attributes: Value,
}

impl Token {
    /// One token from its JSON resource, without a request.
    pub fn from_json(value: &Value) -> Result<Self> {
        resource(value).map(Self::from)
    }

    /// The tokens of a response document.
    pub fn list_from_json(document: &Value) -> Result<Vec<Self>> {
        Ok(resources(document)?.into_iter().map(Self::from).collect())
    }
}

impl From<Resource> for Token {
    fn from(resource: Resource) -> Self {
        let a = &resource.attributes;
        let top_pools = resource.relationships["top_pools"]["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pool| pool["id"].as_str())
            .map(|id| id.split_once('_').map_or(id, |(_, rest)| rest).to_string())
            .collect();
        Self {
            address: text(&a["address"]).unwrap_or_default(),
            name: text(&a["name"]),
            symbol: text(&a["symbol"]),
            decimals: a["decimals"].as_u64().map(|d| d as u32),
            coingecko_coin_id: text(&a["coingecko_coin_id"]),
            price_usd: number(&a["price_usd"]),
            fdv_usd: number(&a["fdv_usd"]),
            market_cap_usd: number(&a["market_cap_usd"]),
            total_reserve_usd: number(&a["total_reserve_in_usd"]),
            volume_usd_h24: number(&a["volume_usd"]["h24"]),
            top_pools,
            attributes: resource.attributes,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    /// Unix seconds of the candle's open.
    pub time: u64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

impl Candle {
    /// The candles of an OHLCV response document
    /// (`data.attributes.ohlcv_list`), in the order the API sent them.
    pub fn list_from_json(document: &Value) -> Result<Vec<Self>> {
        let rows: Vec<[f64; 6]> =
            serde_json::from_value(document["data"]["attributes"]["ohlcv_list"].clone())?;
        Ok(rows
            .into_iter()
            .map(|[time, open, high, low, close, volume]| Candle {
                time: time as u64,
                open,
                high,
                low,
                close,
                volume,
            })
            .collect())
    }
}

/// One swap in a pool, as `.../pools/{pool}/trades` lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Trade {
    pub tx_hash: Option<String>,
    /// The wallet that sent the transaction.
    pub tx_from: Option<String>,
    pub block_number: Option<u64>,
    /// RFC 3339; see [`unix_from_rfc3339`].
    pub block_timestamp: Option<String>,
    /// `"buy"` or `"sell"`, as the API labels the trade.
    pub kind: Option<String>,
    /// Token addresses: what the trader gave and what they got.
    pub from_token: Option<String>,
    pub to_token: Option<String>,
    /// Whole tokens, not atoms.
    pub from_amount: Option<f64>,
    pub to_amount: Option<f64>,
    /// The dollar price each token changed hands at.
    pub price_from_usd: Option<f64>,
    pub price_to_usd: Option<f64>,
    pub volume_usd: Option<f64>,
    /// The API's own flag for a trade far from the pool's price.
    pub is_anomalous: Option<bool>,
    /// Everything the API sent, for fields not lifted out above.
    pub attributes: Value,
}

impl Trade {
    /// One trade from its JSON resource, without a request.
    pub fn from_json(value: &Value) -> Result<Self> {
        resource(value).map(Self::from)
    }

    /// The trades of a response document.
    pub fn list_from_json(document: &Value) -> Result<Vec<Self>> {
        Ok(resources(document)?.into_iter().map(Self::from).collect())
    }
}

impl From<Resource> for Trade {
    fn from(resource: Resource) -> Self {
        let a = &resource.attributes;
        Self {
            tx_hash: text(&a["tx_hash"]),
            tx_from: text(&a["tx_from_address"]),
            block_number: a["block_number"].as_u64(),
            block_timestamp: text(&a["block_timestamp"]),
            kind: text(&a["kind"]),
            from_token: text(&a["from_token_address"]),
            to_token: text(&a["to_token_address"]),
            from_amount: number(&a["from_token_amount"]),
            to_amount: number(&a["to_token_amount"]),
            price_from_usd: number(&a["price_from_in_usd"]),
            price_to_usd: number(&a["price_to_in_usd"]),
            volume_usd: number(&a["volume_in_usd"]),
            is_anomalous: a["is_anomalous"].as_bool(),
            attributes: resource.attributes,
        }
    }
}

/// What a token is, as `.../tokens/{token}/info` describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenInfo {
    pub address: String,
    pub name: Option<String>,
    pub symbol: Option<String>,
    pub decimals: Option<u32>,
    /// CoinGecko's coin id, when the token is listed there.
    pub coingecko_coin_id: Option<String>,
    pub image_url: Option<String>,
    pub categories: Vec<String>,
    /// GeckoTerminal's score, 0 to 100.
    pub gt_score: Option<f64>,
    pub holders: Option<u64>,
    /// `"yes"` or `"no"`: whether someone can still mint the token.
    pub mint_authority: Option<String>,
    /// `"yes"` or `"no"`: whether someone can freeze a holder's account.
    pub freeze_authority: Option<String>,
    /// Everything the API sent, for fields not lifted out above.
    pub attributes: Value,
}

impl TokenInfo {
    /// From the JSON resource or the response document, without a request.
    pub fn from_json(value: &Value) -> Result<Self> {
        resource(value).map(Self::from)
    }

    /// Whether the token's accounts can be frozen; `None` when the API did
    /// not say, which a careful caller treats as yes.
    pub fn can_freeze(&self) -> Option<bool> {
        yes_no(self.freeze_authority.as_deref())
    }

    /// Whether more of the token can be minted; `None` when the API did not
    /// say.
    pub fn can_mint(&self) -> Option<bool> {
        yes_no(self.mint_authority.as_deref())
    }
}

fn yes_no(answer: Option<&str>) -> Option<bool> {
    match answer? {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

impl From<Resource> for TokenInfo {
    fn from(resource: Resource) -> Self {
        let a = &resource.attributes;
        Self {
            address: text(&a["address"]).unwrap_or_default(),
            name: text(&a["name"]),
            symbol: text(&a["symbol"]),
            decimals: a["decimals"].as_u64().map(|d| d as u32),
            coingecko_coin_id: text(&a["coingecko_coin_id"]),
            image_url: text(&a["image_url"]),
            categories: a["categories"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(text)
                .collect(),
            gt_score: number(&a["gt_score"]),
            holders: a["holders"]["count"].as_u64(),
            mint_authority: text(&a["mint_authority"]),
            freeze_authority: text(&a["freeze_authority"]),
            attributes: resource.attributes,
        }
    }
}

/// `/coins/{id}/market_chart`: three series of `(milliseconds, value)`,
/// oldest first. Rows CoinGecko sent without a number are dropped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarketChart {
    pub prices: Vec<(f64, f64)>,
    pub market_caps: Vec<(f64, f64)>,
    pub total_volumes: Vec<(f64, f64)>,
}

impl MarketChart {
    /// From the response document, without a request.
    pub fn from_json(document: &Value) -> Result<Self> {
        let series = |name: &str| -> Result<Vec<(f64, f64)>> {
            let rows = document[name]
                .as_array()
                .ok_or_else(|| anyhow!("market_chart has no `{name}`"))?;
            Ok(rows
                .iter()
                .filter_map(|row| Some((row[0].as_f64()?, number(&row[1])?)))
                .collect())
        };
        Ok(Self {
            prices: series("prices")?,
            market_caps: series("market_caps")?,
            total_volumes: series("total_volumes")?,
        })
    }

    /// Unix seconds and prices, without the rows that have no positive
    /// price.
    pub fn bars(&self) -> (Vec<i64>, Vec<f64>) {
        self.prices
            .iter()
            .filter(|(_, price)| *price > 0.0)
            .map(|(ms, price)| ((ms / 1000.0) as i64, *price))
            .unzip()
    }
}

/// A field that is a number, a numeric string or null, as `/derivatives`
/// mixes them.
fn lenient<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(number(&Value::deserialize(deserializer)?))
}

fn lenient_seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    Ok(lenient(deserializer)?
        .filter(|seconds| *seconds >= 0.0)
        .map(|seconds| seconds as u64))
}

/// One row of `/derivatives`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct DerivativeTicker {
    /// The venue, by name and by CoinGecko's exchange id.
    pub market: Option<String>,
    pub exchange_id: Option<String>,
    pub symbol: Option<String>,
    /// The underlying, as the venue's index names it (`"BTC"`), and as
    /// CoinGecko's coin id (`"bitcoin"`) when it is a listed coin.
    pub index_id: Option<String>,
    pub coin_id: Option<String>,
    /// `"perpetual"` or `"futures"`.
    pub contract_type: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub price: Option<f64>,
    /// The index price the contract tracks.
    #[serde(default, deserialize_with = "lenient")]
    pub index: Option<f64>,
    #[serde(default, deserialize_with = "lenient")]
    pub basis: Option<f64>,
    #[serde(default, deserialize_with = "lenient")]
    pub spread: Option<f64>,
    /// Percent per funding interval of the venue.
    #[serde(default, deserialize_with = "lenient")]
    pub funding_rate: Option<f64>,
    /// Dollars.
    #[serde(default, deserialize_with = "lenient")]
    pub open_interest: Option<f64>,
    /// Dollars.
    #[serde(default, deserialize_with = "lenient")]
    pub volume_24h: Option<f64>,
    /// Unix seconds.
    #[serde(default, deserialize_with = "lenient_seconds")]
    pub last_traded_at: Option<u64>,
    /// Unix seconds; `None` for a perpetual. No dated future was among the
    /// rows the live test read, so the type of a set value is an assumption.
    #[serde(default, deserialize_with = "lenient_seconds")]
    pub expired_at: Option<u64>,
}

impl DerivativeTicker {
    /// The rows of a `/derivatives` response, without a request.
    pub fn list_from_json(document: &Value) -> Result<Vec<Self>> {
        Ok(serde_json::from_value(document.clone())?)
    }
}

/// Unix seconds of an RFC 3339 UTC timestamp (`2026-12-09T12:41:49.000Z`),
/// the form CoinGecko uses for `last_updated` and `pool_created_at`.
pub fn unix_from_rfc3339(text: &str) -> Option<u64> {
    let text = text.strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let time = time.split_once('.').map_or(time, |(whole, _)| whole);
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y.rem_euclid(400);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_convert_to_unix_seconds() {
        assert_eq!(unix_from_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            unix_from_rfc3339("2026-12-09T12:41:49.000Z"),
            Some(1_796_820_109)
        );
        assert_eq!(
            unix_from_rfc3339("2024-02-29T23:59:59Z"),
            Some(1_709_251_199)
        );
        assert_eq!(
            unix_from_rfc3339("2020-05-11T11:35:23.000Z"),
            Some(1_589_196_923)
        );
        for bad in [
            "",
            "2026-12-09",
            "2026-12-09T12:41:49",
            "2026-13-09T12:41:49Z",
            "soon",
        ] {
            assert_eq!(unix_from_rfc3339(bad), None, "{bad}");
        }
    }

    #[test]
    fn onchain_numbers_come_as_strings_numbers_or_null() {
        assert_eq!(number(&serde_json::json!("12.5")), Some(12.5));
        assert_eq!(number(&serde_json::json!(12.5)), Some(12.5));
        assert_eq!(number(&serde_json::json!(null)), None);
        assert_eq!(number(&serde_json::json!("n/a")), None);
        assert_eq!(number(&serde_json::json!("NaN")), None);
    }
}
