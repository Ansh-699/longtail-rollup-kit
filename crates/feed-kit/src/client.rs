//! CoinGecko REST client, a Rust port of Equinox's `coingecko.ts`: one
//! `get` with a 15 s timeout that retries 429, 5xx and network errors with
//! exponential backoff (honouring `Retry-After`), plus typed calls for the
//! endpoints the products use.
//!
//! Every attempt is taken from the [`Budget`]. Errors name the path and the
//! status, never the URL, the response body or the key.
//!
//! `simple_price` and `coins_markets` are decoded from responses recorded
//! from the live API (`tests/fixtures`). The `onchain_*` calls and
//! `pool_ohlcv` need a key, so their decoders are written from the
//! documented response shape and have only seen hand-written samples: treat
//! them as unverified until a key exists.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use crate::budget::Budget;
use crate::plan::Plan;

const TIMEOUT: Duration = Duration::from_secs(15);
const RETRIES: u32 = 3;
const BACKOFF: Duration = Duration::from_secs(1);

type Sleep = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    plan: Plan,
    budget: Arc<Budget>,
    sleep: Sleep,
}

impl Client {
    pub fn new(plan: Plan, budget: Arc<Budget>) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(TIMEOUT).build()?,
            plan,
            budget,
            sleep: Arc::new(|wait| Box::pin(tokio::time::sleep(wait))),
        })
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
            let mut wait = BACKOFF * 2u32.pow(attempt);
            // `without_url`: a proxy base or a future keyed URL must not reach a log.
            let failure = match request.send().await.map_err(reqwest::Error::without_url) {
                Ok(response) if response.status().is_success() => {
                    return response
                        .json::<T>()
                        .await
                        .map_err(reqwest::Error::without_url)
                        .map_err(|error| {
                            anyhow!("CoinGecko {path}: unexpected response: {error}")
                        });
                }
                Ok(response) => {
                    let status = response.status();
                    if status.as_u16() != 429 && !status.is_server_error() {
                        // The body is dropped: an error page can echo the key.
                        bail!("CoinGecko {path}: HTTP {}", status.as_u16());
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
                bail!("CoinGecko {path}: {failure} after {} attempts", attempt + 1);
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
        let document: Document<Resource> = self
            .get(
                &path,
                &[
                    ("aggregate", &aggregate),
                    ("limit", &limit),
                    ("currency", "usd"),
                ],
            )
            .await?;
        let rows: Vec<[f64; 6]> = serde_json::from_value(
            document
                .data
                .attributes
                .get("ohlcv_list")
                .cloned()
                .unwrap_or(Value::Null),
        )
        .map_err(|error| anyhow!("CoinGecko {path}: unexpected candles: {error}"))?;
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
