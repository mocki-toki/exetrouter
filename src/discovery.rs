//! Public model contracts, distinct from an account's short-lived proof of access.
//! Only the normalized, bounded fields below survive a public metadata refresh.
mod cache;
mod cards;
mod pricing;
#[cfg(test)]
mod revision_tests;
mod sources;
pub(crate) use sources::worker;

use crate::{catalog, upstream::CODEX_CLIENT_VERSION, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MAX_MODELS: usize = 192;
const MAX_PRICES: usize = 512;
const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
// Standard nanodollars/token: input, output, cached input; same three for long context.
pub(crate) type Rates = [i64; 6];

pub(crate) use cache::{embedding, embeddings, follow, initialize, rates};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Contract {
    Embeddings,
    Responses {
        context: u64,
        input: u64,
        output: u64,
        image: bool,
        efforts: Vec<String>,
        default_effort: Option<String>,
        verbosity: bool,
    },
}

impl Contract {
    fn valid(&self) -> bool {
        match self {
            Self::Embeddings => true,
            Self::Responses {
                context,
                input,
                output,
                efforts,
                default_effort,
                ..
            } => {
                *context <= 100_000_000
                    && *output > 0
                    && *output < *context
                    && *input > 0
                    && *input <= *context
                    && efforts.len() <= EFFORTS.len()
                    && efforts.iter().enumerate().all(|(i, level)| {
                        EFFORTS.contains(&level.as_str()) && !efforts[..i].contains(level)
                    })
                    && default_effort.as_ref().is_none_or(|e| efforts.contains(e))
            }
        }
    }

    pub(crate) fn metadata(&self, id: &str) -> Option<Value> {
        let Self::Responses {
            context,
            input,
            output,
            image,
            efforts,
            default_effort,
            verbosity,
        } = self
        else {
            return None;
        };
        let modalities: &[&str] = if *image {
            &["text", "image"]
        } else {
            &["text"]
        };
        catalog::Model::parse(&json!({
            "slug": id, "display_name": catalog::display_name(id),
            "context_window": context, "max_context_window": context,
            "auto_compact_token_limit": input, "max_output_tokens": output,
            "default_reasoning_level": default_effort,
            "supported_reasoning_levels": efforts.iter().map(|effort| json!({"effort":effort,"description":effort})).collect::<Vec<_>>(),
            "shell_type":"default", "visibility":"list", "supported_in_api":true,
            "priority":1000, "support_verbosity":verbosity, "truncation_policy":{"mode":"tokens","limit":10000},
            "experimental_supported_tools":[], "input_modalities":modalities
        })).ok()?.metadata
    }
}

fn public_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.' | b'_')
        })
        && !id.contains("..")
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut out = [0; 3];
    for component in &mut out {
        let part = parts.next()?;
        if part.len() > 6
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        *component = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revisions {
    pub(crate) working: String,
    previous: Option<String>,
    latest: Option<String>,
    checked_at: Option<i64>,
    retry_at: Option<i64>,
}

impl Revisions {
    fn candidate(&self, now: i64) -> Option<&str> {
        let latest = self.latest.as_deref()?;
        (version(latest) > version(&self.working)
            && self
                .checked_at
                .is_some_and(|at| (at..at + sources::VERSION_TTL).contains(&now))
            && self.retry_at.is_none_or(|at| now >= at))
        .then_some(latest)
    }

    pub(crate) fn fallback(&self) -> Option<&str> {
        let previous = self.previous.as_deref().unwrap_or(CODEX_CLIENT_VERSION);
        (version(previous) < version(&self.working)).then_some(previous)
    }
}

impl Registry {
    pub(crate) fn candidate(conn: &Connection, now: i64) -> Result<Option<String>> {
        Ok(Self::read(conn)?.codex.candidate(now).map(str::to_owned))
    }

    /// Only a response for the still-pending candidate may change the revision.
    /// No account model list is copied into the shared metadata cache.
    pub(crate) fn trial(
        conn: &Connection,
        revision: &str,
        compatible: bool,
        now: i64,
    ) -> Result<()> {
        let mut registry = Self::read(conn)?;
        let current = &mut registry.codex;
        if current.candidate(now) != Some(revision) {
            return Ok(());
        }
        if compatible {
            current.previous = Some(std::mem::replace(&mut current.working, revision.into()));
            current.retry_at = None;
        } else {
            current.retry_at = Some(now + sources::DOCS_TTL);
            tracing::warn!(event = "codex_catalog_revision_incompatible");
        }
        registry.install(conn, true)
    }

    pub(crate) fn rollback(conn: &Connection, failed: &Revisions, now: i64) -> Result<()> {
        let mut registry = Self::read(conn)?;
        let current = &mut registry.codex;
        if current.working == failed.working && current.fallback() == failed.fallback() {
            if let Some(previous) = current.fallback() {
                current.working = previous.to_owned();
                current.previous = None;
                if current.latest.as_ref() == Some(&failed.working) {
                    current.retry_at = Some(now + sources::DOCS_TTL);
                }
                tracing::warn!(event = "codex_catalog_revision_rolled_back");
                registry.install(conn, true)?;
            }
        }
        Ok(())
    }
}

impl Default for Revisions {
    fn default() -> Self {
        Self {
            working: CODEX_CLIENT_VERSION.into(),
            previous: None,
            latest: None,
            checked_at: None,
            retry_at: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registry {
    format: u8,
    #[serde(default)]
    pub(crate) codex: Revisions,
    models_at: Option<i64>,
    models_partial_at: Option<i64>,
    prices_at: Option<i64>,
    pub(crate) models: BTreeMap<String, Contract>,
    prices: BTreeMap<String, Rates>,
}

impl Registry {
    pub(crate) fn bundled() -> Self {
        serde_json::from_str(include_str!("discovery/bundled.json"))
            .expect("bundled model registry")
    }

    fn valid(&self, now: i64) -> bool {
        let rev = &self.codex;
        self.format == 1
            && [
                Some(&rev.working),
                rev.previous.as_ref(),
                rev.latest.as_ref(),
            ]
            .into_iter()
            .flatten()
            .all(|v| version(v).is_some() && version(v) >= version(CODEX_CLIENT_VERSION))
            && rev
                .previous
                .as_ref()
                .is_none_or(|v| version(v) < version(&rev.working))
            && rev
                .latest
                .as_ref()
                .is_none_or(|v| version(v) >= version(&rev.working))
            && [
                self.models_at,
                self.models_partial_at,
                self.prices_at,
                rev.checked_at,
            ]
            .into_iter()
            .flatten()
            .all(|at| at > 0 && at <= now)
            && rev.retry_at.is_none_or(|at| at > 0 && at <= now + 86400)
            && !self.models.is_empty()
            && self.models.len() <= MAX_MODELS
            && self
                .models
                .iter()
                .all(|(id, model)| public_id(id) && model.valid())
            && !self.prices.is_empty()
            && self.prices.len() <= MAX_PRICES
            && self.prices.iter().all(|(id, rates)| {
                public_id(id)
                    && rates.iter().all(|v| (0..=1_000_000_000).contains(v))
                    && (1..=rates[0]).contains(&rates[2])
                    && (1..=rates[3]).contains(&rates[5])
                    && (rates[1] == 0) == (rates[4] == 0)
            })
    }

    pub(crate) fn report(&self, now: i64) -> crate::doctor::DiscoveryReport {
        let status = |at: Option<i64>| match at {
            Some(t) if (t..t + sources::DOCS_TTL).contains(&now) => "current",
            Some(_) => "stale",
            None => "bundled",
        };
        crate::doctor::DiscoveryReport {
            codex_client_version: self.codex.working.clone(),
            codex_latest: self.codex.latest.clone(),
            codex_checked_at: self.codex.checked_at,
            codex_retry_at: self.codex.retry_at.filter(|at| *at > now),
            platform_contracts: self.models.len(),
            platform_status: match self.models_partial_at {
                Some(at) if status(Some(at)) == "current" => "partial",
                Some(_) => "stale",
                None => status(self.models_at),
            }
            .into(),
            platform_updated_at: self.models_at,
            platform_partial_at: self.models_partial_at,
            prices: self.prices.len(),
            prices_status: status(self.prices_at).into(),
            prices_updated_at: self.prices_at,
        }
    }

    pub(crate) fn read(conn: &Connection) -> Result<Self> {
        let json: String =
            conn.query_row("SELECT document FROM temp.exr_registry", [], |r| r.get(0))?;
        Ok(serde_json::from_str(&json)?)
    }
}
