//! Which CoinGecko API a service talks to. Plans (docs.coingecko.com, Dec 2026):
//!
//! ```text
//! public  https://api.coingecko.com/api/v3/      no key, a few calls a minute per IP
//! demo    https://api.coingecko.com/api/v3/      header x-cg-demo-api-key
//! pro     https://pro-api.coingecko.com/api/v3/  header x-cg-pro-api-key (Analyst and up)
//! ```
//!
//! The key only ever travels in its header. It is never logged, never put
//! in a URL, and [`Plan`]'s `Debug` output hides it.

use std::fmt;

use anyhow::{bail, Result};

pub const PUBLIC_BASE: &str = "https://api.coingecko.com/api/v3/";
pub const PRO_BASE: &str = "https://pro-api.coingecko.com/api/v3/";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanKind {
    Public,
    Demo,
    Pro,
}

#[derive(Clone)]
pub struct Plan {
    pub kind: PlanKind,
    /// Ends with a slash.
    pub base: String,
    key: Option<String>,
}

impl Plan {
    /// From `COINGECKO_PLAN` and `COINGECKO_API_KEY`.
    pub fn from_env() -> Result<Self> {
        Self::from_vars(
            std::env::var("COINGECKO_PLAN").ok().as_deref(),
            std::env::var("COINGECKO_API_KEY").ok().as_deref(),
        )
    }

    /// A key alone means a demo key; `plan = "pro"` switches to the paid API.
    pub fn from_vars(plan: Option<&str>, key: Option<&str>) -> Result<Self> {
        let key = key.map(str::trim).filter(|k| !k.is_empty());
        let plan = plan.map(str::trim).filter(|p| !p.is_empty());
        let kind = match plan.unwrap_or(if key.is_some() { "demo" } else { "public" }) {
            "public" => PlanKind::Public,
            "demo" => PlanKind::Demo,
            "pro" => PlanKind::Pro,
            other => bail!("COINGECKO_PLAN must be public, demo or pro, not {other}"),
        };
        if kind != PlanKind::Public && key.is_none() {
            bail!(
                "COINGECKO_PLAN={} needs COINGECKO_API_KEY",
                plan.unwrap_or("demo")
            );
        }
        Ok(Self {
            kind,
            base: if kind == PlanKind::Pro {
                PRO_BASE
            } else {
                PUBLIC_BASE
            }
            .to_string(),
            // The public plan sends no key even when one is configured.
            key: key.filter(|_| kind != PlanKind::Public).map(str::to_string),
        })
    }

    /// Points the plan at another server: a local mock in tests, or a proxy.
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = format!("{}/", base.trim_end_matches('/'));
        self
    }

    /// The header that carries the key, if the plan has one.
    pub fn header(&self) -> Option<(&'static str, &str)> {
        let name = match self.kind {
            PlanKind::Public => return None,
            PlanKind::Demo => "x-cg-demo-api-key",
            PlanKind::Pro => "x-cg-pro-api-key",
        };
        self.key.as_deref().map(|key| (name, key))
    }

    /// Seconds between polls of one endpoint that keep the plan inside its
    /// quota when nothing else is configured.
    pub fn default_poll_seconds(&self) -> u64 {
        match self.kind {
            PlanKind::Public => 60,
            PlanKind::Demo => 300,
            PlanKind::Pro => 30,
        }
    }

    /// `text` with the key replaced, for anything that is about to be
    /// logged or returned and was built from data the server sent.
    pub fn redact(&self, text: &str) -> String {
        match &self.key {
            Some(key) => text.replace(key.as_str(), "[redacted]"),
            None => text.to_string(),
        }
    }
}

impl fmt::Debug for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plan")
            .field("kind", &self.kind)
            .field("base", &self.base)
            .field("key", &self.key.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_plan_has_its_base_and_header() {
        let public = Plan::from_vars(None, None).unwrap();
        assert_eq!(
            (public.kind, public.base.as_str()),
            (PlanKind::Public, PUBLIC_BASE)
        );
        assert_eq!(public.header(), None);

        let demo = Plan::from_vars(None, Some("CG-demo")).unwrap();
        assert_eq!(
            (demo.kind, demo.base.as_str()),
            (PlanKind::Demo, PUBLIC_BASE)
        );
        assert_eq!(demo.header(), Some(("x-cg-demo-api-key", "CG-demo")));

        let pro = Plan::from_vars(Some("pro"), Some(" CG-pro ")).unwrap();
        assert_eq!((pro.kind, pro.base.as_str()), (PlanKind::Pro, PRO_BASE));
        assert_eq!(pro.header(), Some(("x-cg-pro-api-key", "CG-pro")));

        // An explicit public plan sends no key even if one is set.
        let forced = Plan::from_vars(Some("public"), Some("CG-demo")).unwrap();
        assert_eq!(forced.header(), None);
    }

    #[test]
    fn a_paid_plan_without_a_key_is_a_configuration_error() {
        let error = Plan::from_vars(Some("pro"), None).unwrap_err().to_string();
        assert!(error.contains("COINGECKO_API_KEY"), "{error}");
        assert!(Plan::from_vars(Some("demo"), Some("  ")).is_err());
        let error = Plan::from_vars(Some("gold"), Some("x"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("COINGECKO_PLAN"), "{error}");
    }

    #[test]
    fn the_key_never_shows_in_debug_output_and_can_be_redacted() {
        let plan = Plan::from_vars(Some("pro"), Some("CG-secret")).unwrap();
        let debug = format!("{plan:?}");
        assert!(!debug.contains("CG-secret"), "{debug}");
        assert!(debug.contains("[redacted]"));
        assert_eq!(plan.redact("bad key CG-secret!"), "bad key [redacted]!");
    }

    #[test]
    fn the_base_can_point_at_a_mock() {
        let plan = Plan::from_vars(None, None)
            .unwrap()
            .with_base("http://127.0.0.1:9");
        assert_eq!(plan.base, "http://127.0.0.1:9/");
        let plan = plan.with_base("http://127.0.0.1:9/api/");
        assert_eq!(plan.base, "http://127.0.0.1:9/api/");
    }
}
