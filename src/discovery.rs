//! Public model contracts, distinct from an account's short-lived proof of access.
//! Only the normalized, bounded fields below survive a public metadata refresh.
mod cache;
mod cards;
mod pricing;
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

pub(crate) use cache::{embedding, embeddings, initialize, rates};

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
            && [self.models_at, self.prices_at, rev.checked_at]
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
                    && rates[0] > 0
                    && rates[3] > 0
            })
    }

    pub(crate) fn read(conn: &Connection) -> Result<Self> {
        let json: String =
            conn.query_row("SELECT document FROM temp.exr_registry", [], |r| r.get(0))?;
        Ok(serde_json::from_str(&json)?)
    }
}
