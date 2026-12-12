//! CoinGecko CGSimplePrice. A session ends on disconnect, silence or quota
//! exhaustion. A caller can reconnect without restamping its last observation.
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
};

use crate::{client::Client, now_s, plan::PlanKind};

const CHANNEL: &str = r#"{"channel":"CGSimplePrice"}"#;
const IDLE: Duration = Duration::from_secs(45);

impl Client {
    /// Stream validated USD quotes, delivering the provider's timestamp.
    /// The API key never travels in a URL or to a caller-supplied origin.
    pub async fn stream_prices(
        &self,
        ids: &[&str],
        receive: impl FnMut(&str, f64, u64),
    ) -> Result<()> {
        self.session("wss://stream.coingecko.com/v1", ids, receive)
            .await
    }

    async fn session(
        &self,
        endpoint: &str,
        ids: &[&str],
        mut receive: impl FnMut(&str, f64, u64),
    ) -> Result<()> {
        ensure!(
            self.plan().kind == PlanKind::Pro,
            "streaming needs COINGECKO_PLAN=pro"
        );
        ensure!(
            (1..=100).contains(&ids.len()) && !ids.contains(&""),
            "expected 1 to 100 coin IDs"
        );
        let (header, key) = self.plan().header().context("missing stream key")?;
        let mut request = endpoint.into_client_request()?;
        request.headers_mut().insert(header, key.parse()?);
        // 0.1 credits per response. Reserve each group of ten before it is
        // consumed, rounding a partial group up when a connection closes.
        self.budget().acquire().await?;
        let (mut socket, _) = timeout(Duration::from_secs(10), connect_async(request))
            .await?
            .map_err(|_| anyhow::anyhow!("CoinGecko stream handshake failed"))?;
        let subscribe = json!({"command":"subscribe","identifier":CHANNEL});
        socket.send(Message::text(subscribe.to_string())).await?;
        let mut deadline = Instant::now() + IDLE;
        let mut remaining = 10;
        let mut subscribed = false;
        loop {
            let frame = timeout_at(deadline, socket.next())
                .await
                .context("no stream prices for 45 seconds")?
                .context("stream disconnected")??;
            let Message::Text(text) = frame else {
                if frame.is_close() {
                    bail!("stream closed")
                }
                // tungstenite automatically queues Pong on receiving Ping.
                continue;
            };
            let row: Value = serde_json::from_str(&text)?;
            if row["type"] == "confirm_subscription" && row["identifier"] == CHANNEL && !subscribed
            {
                let data = json!({"action":"set_tokens","coin_id":ids,"vs_currencies":["usd"]});
                let set = json!({"command":"message","identifier":CHANNEL,"data":data.to_string()});
                socket.send(Message::text(set.to_string())).await?;
                subscribed = true;
            }
            if row["type"] == "reject_subscription"
                || row["code"].as_u64().is_some_and(|c| c >= 4000)
            {
                bail!("CoinGecko rejected the subscription");
            }
            if subscribed && row["c"] == "C1" && row["vs"] == "usd" {
                if let (Some(id), Some(price), Some(t)) =
                    (row["i"].as_str(), row["p"].as_f64(), row["t"].as_u64())
                {
                    if ids.contains(&id)
                        && price.is_finite()
                        && price > 0.0
                        && (1..=now_s()).contains(&t)
                    {
                        receive(id, price, t);
                        deadline = Instant::now() + IDLE;
                    }
                }
            }
            remaining -= 1;
            if remaining == 0 {
                self.budget().acquire().await?;
                remaining = 10;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{budget::Budget, plan::Plan};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    #[tokio::test]
    async fn subscription_filters_frames_accounts_for_credits_and_stops() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1", server.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let tcp = server.accept().await.unwrap().0;
            let mut ws =
                tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, res: Response| {
                    assert_eq!(req.uri().to_string(), "/v1");
                    assert_eq!(req.headers()["x-cg-pro-api-key"], "test-key");
                    Ok(res)
                })
                .await
                .unwrap();
            let sub: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(sub["identifier"], CHANNEL);
            ws.send(Message::text(
                json!({"type":"confirm_subscription","identifier":CHANNEL}).to_string(),
            ))
            .await
            .unwrap();
            let set: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            let data: Value = serde_json::from_str(set["data"].as_str().unwrap()).unwrap();
            assert_eq!(
                data,
                json!({"action":"set_tokens","coin_id":["solana"],"vs_currencies":["usd"]})
            );
            let good = json!({"c":"C1","i":"solana","vs":"usd","p":150.0,"t":1234});
            for (field, value) in [
                ("c", json!("G1")),
                ("i", json!("bitcoin")),
                ("vs", json!("eur")),
                ("p", Value::Null),
                ("p", json!(0)),
                ("t", json!(0)),
                ("t", json!(now_s() + 600)),
                ("t", Value::Null),
            ] {
                let mut bad = good.clone();
                bad[field] = value;
                ws.send(Message::text(bad.to_string())).await.unwrap();
            }
            ws.send(Message::text(good.to_string())).await.unwrap();
        });
        let plan = Plan::from_vars(Some("pro"), Some("test-key")).unwrap();
        let client = Client::new(plan, Arc::new(Budget::new(500, 1))).unwrap();
        let mut prices = vec![];
        let error = client
            .session(&url, &["solana"], |id, p, t| {
                prices.push((id.to_owned(), p, t))
            })
            .await
            .unwrap_err();
        task.await.unwrap();
        assert_eq!(prices, [("solana".to_owned(), 150.0, 1234)]);
        assert!(error.to_string().contains("budget"));
    }
}
