//! Call budget: requests are spaced to stay under the plan's per-minute
//! limit, counted against a monthly budget, and a polling plan that cannot
//! fit the month is refused before the service starts.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Result};
use tokio::time::Instant;

use crate::plan::PlanKind;

const MONTH: Duration = Duration::from_secs(30 * 24 * 3600);

/// One recurring poll of a service: `calls` requests every `every`.
#[derive(Clone, Debug)]
pub struct Poll {
    pub name: String,
    pub every: Duration,
    pub calls: u32,
}

impl Poll {
    pub fn new(name: &str, every: Duration, calls: u32) -> Self {
        Self {
            name: name.to_string(),
            every,
            calls,
        }
    }

    /// Requests in a 30-day month, rounded up.
    pub fn per_month(&self) -> u64 {
        let every_ms = self.every.as_millis().max(1);
        (MONTH.as_millis().div_ceil(every_ms) as u64).saturating_mul(u64::from(self.calls))
    }

    fn per_minute(&self) -> f64 {
        f64::from(self.calls) * 60.0 / self.every.as_secs_f64().max(0.001)
    }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetStatus {
    pub per_minute: u32,
    pub monthly: u64,
    /// What the polling plan given to [`Budget::plan`] needs in a month.
    pub planned_per_month: u64,
    /// Requests made in the current 30-day window. The window starts with
    /// the first request and the count is lost on restart.
    pub used_this_month: u64,
    pub used_total: u64,
    /// Requests refused because the monthly budget was spent.
    pub refused: u64,
}

struct State {
    next_free: Instant,
    // ponytail: the month's count lives in memory and restarts with the
    // process. Persist it (a small file is not API data) if a service
    // restarts often enough for that to matter.
    month_start: Option<Instant>,
    status: BudgetStatus,
}

pub struct Budget {
    spacing: Duration,
    state: Mutex<State>,
}

impl Budget {
    pub fn new(per_minute: u32, monthly: u64) -> Self {
        let per_minute = per_minute.max(1);
        Self {
            spacing: Duration::from_secs(60) / per_minute,
            state: Mutex::new(State {
                next_free: Instant::now(),
                month_start: None,
                status: BudgetStatus {
                    per_minute,
                    monthly,
                    ..BudgetStatus::default()
                },
            }),
        }
    }

    /// `CG_PER_MINUTE` and `CG_MONTHLY_BUDGET`, else the plan's published
    /// limits (Dec 2026: demo 30 a minute and 10,000 a month, Analyst 500 a
    /// minute and 500,000 a month). The keyless API has no monthly quota;
    /// 5 a minute keeps a shared IP out of trouble.
    pub fn from_env(kind: PlanKind) -> Result<Self> {
        let (per_minute, monthly) = match kind {
            PlanKind::Public => (5, 5 * 60 * 24 * 30),
            PlanKind::Demo => (30, 10_000),
            PlanKind::Pro => (500, 500_000),
        };
        let read = |name: &str, default: u64| -> Result<u64> {
            match std::env::var(name) {
                Ok(text) if text.trim().is_empty() => Ok(default),
                Ok(text) => match text.trim().parse() {
                    Ok(value) => Ok(value),
                    Err(_) => bail!("{name} must be a whole number, not {text:?}"),
                },
                Err(_) => Ok(default),
            }
        };
        Ok(Self::new(
            read("CG_PER_MINUTE", per_minute)? as u32,
            read("CG_MONTHLY_BUDGET", monthly)?,
        ))
    }

    /// Call once at startup with every poll the service will run. Fails
    /// when together they need more than the monthly budget or the
    /// per-minute limit, so a misconfigured service stops before it spends
    /// the quota.
    pub fn plan(&self, polls: &[Poll]) -> Result<()> {
        let mut state = self.state.lock().expect("budget lock");
        let planned: u64 = polls.iter().map(Poll::per_month).sum();
        let rate: f64 = polls.iter().map(Poll::per_minute).sum();
        state.status.planned_per_month = planned;
        let (monthly, per_minute) = (state.status.monthly, state.status.per_minute);
        let detail = || {
            polls
                .iter()
                .map(|p| format!("{} {} a month", p.name, p.per_month()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if planned > monthly {
            bail!(
                "the polling plan needs {planned} calls a month but CG_MONTHLY_BUDGET is {monthly} ({})",
                detail()
            );
        }
        if rate > f64::from(per_minute) {
            bail!("the polling plan needs {rate:.0} calls a minute but the limit is {per_minute}");
        }
        Ok(())
    }

    /// Takes one request: waits for its slot under the per-minute limit, or
    /// fails when the monthly budget is spent.
    pub async fn acquire(&self) -> Result<()> {
        let slot = {
            let mut state = self.state.lock().expect("budget lock");
            let now = Instant::now();
            if state
                .month_start
                .is_none_or(|start| now.duration_since(start) >= MONTH)
            {
                state.month_start = Some(now);
                state.status.used_this_month = 0;
            }
            if state.status.used_this_month >= state.status.monthly {
                state.status.refused += 1;
                bail!(
                    "CoinGecko monthly budget of {} calls is spent",
                    state.status.monthly
                );
            }
            state.status.used_this_month += 1;
            state.status.used_total += 1;
            let slot = state.next_free.max(now);
            state.next_free = slot + self.spacing;
            slot
        };
        tokio::time::sleep_until(slot).await;
        Ok(())
    }

    pub fn status(&self) -> BudgetStatus {
        self.state.lock().expect("budget lock").status.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_counts_its_month() {
        // Every 5 minutes, one call: 8,640 in 30 days.
        assert_eq!(
            Poll::new("prices", Duration::from_secs(300), 1).per_month(),
            8_640
        );
        assert_eq!(
            Poll::new("pools", Duration::from_secs(10), 3).per_month(),
            777_600
        );
        // A partial interval still costs a call.
        assert_eq!(
            Poll::new("daily", Duration::from_secs(7 * 3600), 1).per_month(),
            103
        );
    }

    #[test]
    fn a_plan_over_the_monthly_budget_is_refused_at_startup() {
        let budget = Budget::new(30, 10_000);
        budget
            .plan(&[Poll::new("prices", Duration::from_secs(300), 1)])
            .unwrap();
        assert_eq!(budget.status().planned_per_month, 8_640);
        let error = budget
            .plan(&[
                Poll::new("prices", Duration::from_secs(300), 1),
                Poll::new("pools", Duration::from_secs(600), 1),
            ])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("12960") && error.contains("10000"),
            "{error}"
        );
        assert!(error.contains("pools 4320 a month"), "{error}");
    }

    #[test]
    fn a_plan_over_the_per_minute_limit_is_refused() {
        // 120 calls a minute fits a month of 10 million but not 30 a minute.
        let budget = Budget::new(30, 10_000_000);
        let error = budget
            .plan(&[Poll::new("ticks", Duration::from_millis(500), 1)])
            .unwrap_err()
            .to_string();
        assert!(error.contains("120 calls a minute"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn requests_are_spaced_under_the_per_minute_limit() {
        let budget = Budget::new(30, 1_000);
        let started = Instant::now();
        for _ in 0..31 {
            budget.acquire().await.unwrap();
        }
        // 30 a minute is one every two seconds: the 31st leaves a minute in.
        assert_eq!(started.elapsed(), Duration::from_secs(60));
        // After a quiet spell the next one goes at once, with no burst saved up.
        tokio::time::sleep(Duration::from_secs(600)).await;
        let resumed = Instant::now();
        budget.acquire().await.unwrap();
        budget.acquire().await.unwrap();
        assert_eq!(resumed.elapsed(), Duration::from_secs(2));
        assert_eq!(budget.status().used_total, 33);
    }

    #[tokio::test(start_paused = true)]
    async fn a_spent_month_refuses_until_the_window_rolls() {
        let budget = Budget::new(600, 3);
        for _ in 0..3 {
            budget.acquire().await.unwrap();
        }
        let error = budget.acquire().await.unwrap_err().to_string();
        assert!(error.contains("monthly budget of 3"), "{error}");
        let status = budget.status();
        assert_eq!((status.used_this_month, status.refused), (3, 1));
        tokio::time::sleep(MONTH).await;
        budget.acquire().await.unwrap();
        assert_eq!(budget.status().used_this_month, 1);
    }
}
