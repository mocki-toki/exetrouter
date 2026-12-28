//! Account-visible model metadata and explicit client-specific projections.
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub(crate) const CACHE_TTL_SECONDS: i64 = 15 * 60;
pub(crate) const STALE_GRACE_SECONDS: i64 = 5 * 60;
pub(crate) const PERSISTENT_MODEL: &str = "gpt-6.3-astra";
const PERSISTENT_VARIANT: &str = "persistent";

pub(crate) fn within_grace(updated_at: i64, now: i64) -> bool {
    updated_at <= now && now.saturating_sub(updated_at) < CACHE_TTL_SECONDS + STALE_GRACE_SECONDS
}

// `a` is the account alias; ?2 is now and ?3 is the normal TTL.
pub(crate) const ROUTABLE_SQL: &str = "a.catalog_updated_at<=?2 AND (
    a.catalog_updated_at>?2-?3 OR (
        a.catalog_updated_at>?2-?3-?4 AND EXISTS(
            SELECT 1 FROM oauth_health h WHERE h.account_id=a.id AND h.generation=a.generation
            AND h.scope='catalog' AND h.reason='catalog_transient' AND h.retry_at>?2
        )
    )
)";

pub(crate) fn fresh(updated_at: Option<i64>, now: i64) -> bool {
    updated_at.is_some_and(|at| at <= now && now.saturating_sub(at) < CACHE_TTL_SECONDS)
}

// Model-owned fields from the pinned Codex ModelInfo schema. Never expose
// account/credential fields or arbitrary additions to an upstream response.
const FIELDS: &[&str] = &[
    "slug",
    "display_name",
    "description",
    "default_reasoning_level",
    "supported_reasoning_levels",
    "shell_type",
    "visibility",
    "supported_in_api",
    "priority",
    "additional_speed_tiers",
    "service_tiers",
    "default_service_tier",
    "available_access_programs",
    "availability_nux",
    "upgrade",
    "model_messages",
    "include_skills_usage_instructions",
    "include_plugin_usage_instructions",
    "include_apps_usage_instructions",
    "supports_reasoning_summary_parameter",
    "default_reasoning_summary",
    "support_verbosity",
    "default_verbosity",
    "apply_patch_tool_type",
    "web_search_tool_type",
    "truncation_policy",
    "supports_image_detail_original",
    "context_window",
    "max_context_window",
    "auto_compact_token_limit",
    "comp_hash",
    "effective_context_window_percent",
    "experimental_supported_tools",
    "input_modalities",
    "supports_search_tool",
    "supports_experimental_context",
    "use_responses_lite",
    "supports_reasoning_effort_updates",
    "node_repl_auto_review_required",
    "node_repl_disabled",
    "auto_review_model_override",
    "model_specialty",
    "tool_mode",
    "multi_agent_version",
    "multi_agent_reasoning_effort",
    "guardian",
    "prefer_websockets",
    "supports_parallel_tool_calls",
    "max_output_tokens",
];
const REQUIRED: &[&str] = &[
    "supported_reasoning_levels",
    "shell_type",
    "visibility",
    "supported_in_api",
    "priority",
    "support_verbosity",
    "truncation_policy",
    "experimental_supported_tools",
    "input_modalities",
];

#[derive(Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub object: String,
    pub owned_by: String,
    pub display_name: String,
    #[serde(default = "codex_source")]
    pub source: String,
    /// A configured Platform project can serve this Codex ID after quota fallback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub platform_fallback: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(
        default,
        rename = "exetrouter",
        skip_serializing_if = "Option::is_none"
    )]
    pub metadata: Option<Value>,
}

fn codex_source() -> String {
    "codex".into()
}

/// Apply the same effort policy to fresh descriptors, existing caches and
/// model exports read from older servers. Service tiers are independent.
pub(crate) fn filter_efforts(meta: &mut Value) {
    if let Some(levels) = meta
        .get_mut("supported_reasoning_levels")
        .and_then(Value::as_array_mut)
    {
        levels.retain(|level| level["effort"] != "ultra");
    }
    if meta["default_reasoning_level"] == "ultra" {
        meta["default_reasoning_level"] = meta["supported_reasoning_levels"]
            .as_array()
            .and_then(|levels| {
                levels
                    .iter()
                    .filter_map(|level| level["effort"].as_str())
                    .find(|&effort| effort != PERSISTENT_VARIANT && effort != "disabled")
            })
            .map_or(Value::Null, Value::from);
    }
    if meta["multi_agent_reasoning_effort"] == "ultra" {
        meta.as_object_mut()
            .unwrap()
            .remove("multi_agent_reasoning_effort");
    }
}

/// Presentation only: model IDs and request parameters never pass through this.
pub fn display_name(name: &str) -> String {
    name.replace('-', " ")
        .split_whitespace()
        .map(|word| match word.to_ascii_lowercase().as_str() {
            "gpt" => "GPT".into(),
            "sol" => "Sol".into(),
            "astra" => "Astra".into(),
            "terra" => "Terra".into(),
            "luna" => "Luna".into(),
            "codex" => "Codex".into(),
            "mini" => "Mini".into(),
            "nano" => "Nano".into(),
            "pro" => "Pro".into(),
            "image" => "Image".into(),
            _ => word.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Model {
    pub(crate) fn is_embedding(&self) -> bool {
        self.source == "platform" && self.capabilities.iter().any(|c| c == "embeddings")
    }

    pub(crate) fn present(&mut self) {
        self.display_name = display_name(&self.display_name);
        self.capabilities.clear();
        if let Some(meta) = &mut self.metadata {
            filter_efforts(meta);
            meta["display_name"] = json!(self.display_name);
            if meta["supported_reasoning_levels"]
                .as_array()
                .is_some_and(|levels| {
                    levels.iter().any(|level| {
                        level["effort"]
                            .as_str()
                            .is_some_and(|effort| effort != "none")
                    })
                })
            {
                self.capabilities.push("reasoning".into());
            }
            if meta["shell_type"]
                .as_str()
                .is_some_and(|shell| !shell.is_empty() && shell != "none")
            {
                self.capabilities.push("tools".into());
            }
            if meta["input_modalities"]
                .as_array()
                .is_some_and(|m| m.iter().any(|v| v == "image"))
            {
                self.capabilities.push("image_input".into());
            }
        }
        // The native image adapter implements these two operations explicitly.
        if self.id == "gpt-image-2" {
            self.capabilities
                .extend(["image_generation".into(), "image_editing".into()]);
        }
    }
    pub(crate) fn parse(row: &Value) -> Result<Self> {
        let id = row["slug"].as_str().ok_or("catalog model ID missing")?;
        let name = row["display_name"].as_str().unwrap_or(id);
        if id.is_empty()
            || id.len() > 128
            || id.chars().any(char::is_control)
            || name.len() > 256
            || name.chars().any(char::is_control)
        {
            return Err("invalid catalog model identity".into());
        }
        let fields: Map<String, Value> = FIELDS
            .iter()
            .filter_map(|field| {
                row.get(*field)
                    .map(|value| ((*field).into(), value.clone()))
            })
            .collect();
        let mut metadata = Value::Object(fields);
        metadata["display_name"] = json!(name);
        if serde_json::to_vec(&metadata)?.len() > 262_144 {
            return Err("model metadata exceeds 256 KiB".into());
        }
        filter_efforts(&mut metadata);
        for field in [
            "context_window",
            "max_context_window",
            "auto_compact_token_limit",
            "max_output_tokens",
        ] {
            if let Some(value) = metadata.get(field).filter(|v| !v.is_null()) {
                if !value.as_u64().is_some_and(|n| n > 0 && n <= 100_000_000) {
                    return Err("invalid model token limit".into());
                }
            }
        }
        if let Some(value) = metadata.get("effective_context_window_percent") {
            if !value.as_u64().is_some_and(|n| n > 0 && n <= 100) {
                return Err("invalid model context percentage".into());
            }
        }
        Ok(Self {
            id: id.into(),
            object: "model".into(),
            owned_by: "openai".into(),
            display_name: name.into(),
            source: codex_source(),
            platform_fallback: false,
            capabilities: Vec::new(),
            metadata: Some(metadata),
        })
    }

    /// Intersect numeric limits and advertised capabilities across accounts.
    /// Incompatible model protocols cannot produce an authoritative descriptor.
    pub(crate) fn merge(&mut self, other: Self) {
        let (Some(left), Some(right)) = (&mut self.metadata, other.metadata) else {
            self.metadata = None;
            return;
        };
        let Some(fields) = left.as_object_mut() else {
            self.metadata = None;
            return;
        };
        for field in FIELDS {
            if matches!(
                *field,
                "context_window"
                    | "max_context_window"
                    | "auto_compact_token_limit"
                    | "effective_context_window_percent"
                    | "max_output_tokens"
            ) {
                let default = if *field == "effective_context_window_percent" {
                    Some(95)
                } else {
                    None
                };
                let a = fields.get(*field).and_then(Value::as_u64).or(default);
                let b = right[*field].as_u64().or(default);
                match (a, b) {
                    (Some(a), Some(b)) => {
                        fields.insert((*field).into(), json!(a.min(b)));
                    }
                    _ => {
                        fields.remove(*field);
                    }
                }
            } else if *field == "supports_experimental_context" {
                // An account-specific opt-in is a capability, not a protocol
                // conflict. Advertise it only when every account enables it.
                let supported = fields.get(*field).and_then(Value::as_bool) == Some(true)
                    && right[*field].as_bool() == Some(true);
                fields.insert((*field).into(), json!(supported));
            } else if matches!(*field, "additional_speed_tiers" | "service_tiers") {
                // Optional tiers can vary by account. Keep only shared entries;
                // missing or unrecognized lists grant no advertised capability.
                if fields.contains_key(*field) || right.get(*field).is_some() {
                    let common = fields
                        .get(*field)
                        .and_then(Value::as_array)
                        .zip(right.get(*field).and_then(Value::as_array))
                        .map_or_else(Vec::new, |(a, b)| {
                            a.iter().filter(|tier| b.contains(tier)).cloned().collect()
                        });
                    fields.insert((*field).into(), Value::Array(common));
                }
            } else if matches!(
                *field,
                "supported_reasoning_levels" | "input_modalities" | "experimental_supported_tools"
            ) {
                if let (Some(a), Some(b)) = (
                    fields.get(*field).and_then(Value::as_array),
                    right[*field].as_array(),
                ) {
                    let common = a
                        .iter()
                        .filter(|a| {
                            b.iter().any(|b| {
                                if *field == "supported_reasoning_levels" {
                                    a["effort"] == b["effort"]
                                } else {
                                    *a == b
                                }
                            })
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    fields.insert((*field).into(), json!(common));
                } else {
                    self.metadata = None;
                    return;
                }
            } else if matches!(
                *field,
                "display_name"
                    | "description"
                    | "priority"
                    | "availability_nux"
                    | "upgrade"
                    | "default_reasoning_level"
            ) {
                // Presentation fields do not change request shaping.
            } else if fields.get(*field) != right.get(*field) {
                // Do not advertise a tool mode, instructions or default tier that
                // depends on which account later receives the request.
                self.metadata = None;
                return;
            }
        }
        if !fields
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
            .is_some_and(|levels| {
                levels
                    .iter()
                    .any(|level| fields.get("default_reasoning_level") == level.get("effort"))
            })
        {
            let effort = fields
                .get("supported_reasoning_levels")
                .and_then(Value::as_array)
                .and_then(|levels| levels.first())
                .and_then(|level| level.get("effort"))
                .cloned()
                .unwrap_or(Value::Null);
            fields.insert("default_reasoning_level".into(), effort);
        }
    }
}

fn codex_metadata(model: &Model) -> Result<&Value> {
    let value = model
        .metadata
        .as_ref()
        .ok_or("model metadata differs across accounts")?;
    if REQUIRED.iter().any(|field| value.get(*field).is_none()) {
        return Err("authoritative model metadata unavailable".into());
    }
    Ok(value)
}

pub fn codex(models: &[Model]) -> Result<Value> {
    let metadata = models
        .iter()
        .filter(|model| !model.is_embedding())
        .filter_map(|model| match codex_metadata(model) {
            Err(_) if model.source == "platform" => None,
            result => Some(result),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"models":metadata}))
}

pub fn opencode_v1(models: &[Model]) -> Result<Value> {
    opencode_projection(models, true)
}

pub fn opencode_v2(models: &[Model]) -> Result<Value> {
    opencode_projection(models, false)
}

fn opencode_model(model: &Model, v1: bool) -> Result<Value> {
    let meta = model
        .metadata
        .as_ref()
        .ok_or("model metadata differs across accounts")?;
    let context = meta["context_window"]
        .as_u64()
        .or_else(|| meta["max_context_window"].as_u64())
        .ok_or("model context window unavailable")?;
    let percent = meta["effective_context_window_percent"]
        .as_u64()
        .unwrap_or(95);
    let input =
        (context * percent / 100).min(meta["auto_compact_token_limit"].as_u64().unwrap_or(context));
    let modalities = meta["input_modalities"]
        .as_array()
        .ok_or("model input modalities unavailable")?;
    let levels = meta["supported_reasoning_levels"]
        .as_array()
        .ok_or("model reasoning levels unavailable")?;
    // Both clients manage their own reminders on subscription routes.
    let standard_levels = || {
        levels
            .iter()
            .filter_map(|level| level["effort"].as_str())
            .filter(|&effort| !matches!(effort, PERSISTENT_VARIANT | "disabled"))
    };
    let mut variants = standard_levels()
        .map(|effort| json!({"id":effort,"settings":{"reasoningEffort":effort}}))
        .collect::<Vec<_>>();
    if !v1 && model.id == PERSISTENT_MODEL {
        if model.source == "platform" {
            variants.push(json!({
                "id":PERSISTENT_VARIANT,
                "settings":{"experimental":{"persistentReasoning":{"deadline":"24h"}}}
            }));
        } else if model.source == "codex"
            && levels.iter().any(|l| l["effort"] == PERSISTENT_VARIANT)
        {
            variants.push(json!({
                "id":PERSISTENT_VARIANT,
                "settings":{"reasoningEffort":"disabled","reasoningSummary":"auto","include":["reasoning.encrypted_content"]}
            }));
        }
    }
    let mut settings = json!({});
    if let Some(effort) = meta["default_reasoning_level"]
        .as_str()
        .filter(|&effort| !matches!(effort, PERSISTENT_VARIANT | "disabled"))
    {
        settings["reasoningEffort"] = json!(effort);
    }
    if let Some(summary) = meta["default_reasoning_summary"].as_str() {
        settings["reasoningSummary"] = json!(summary);
    }
    if meta["support_verbosity"] == true {
        if let Some(verbosity) = meta["default_verbosity"].as_str() {
            settings["textVerbosity"] = json!(verbosity);
        }
    }
    if v1 {
        let mut variants = standard_levels()
            .map(|effort| (effort.to_owned(), json!({"reasoningEffort":effort})))
            .collect::<Map<String, Value>>();
        // V1 merges its generated OpenAI effort presets into explicit variants.
        // Disable presets absent from the account-visible reasoning levels.
        for effort in ["none", "minimal", "low", "medium", "high", "xhigh"] {
            variants
                .entry(effort.to_owned())
                .or_insert_with(|| json!({"disabled":true}));
        }
        let reasoning = standard_levels().any(|effort| effort != "none");
        settings["store"] = json!(false);
        return Ok(json!({
            "name":model.display_name,
            "limit":{"context":context,"input":input,"output":meta["max_output_tokens"].as_u64().unwrap_or(0)},
            "tool_call":true,"reasoning":reasoning,
            "modalities":{"input":modalities,"output":["text"]},
            "options":settings,"variants":variants
        }));
    }
    Ok(json!({
        "name":model.display_name,
        "limit":{"context":context,"input":input,"output":meta["max_output_tokens"].as_u64().unwrap_or(0)},
        "capabilities":{"tools":true,"input":modalities,"output":["text"]},
        "variants":variants,"settings":settings
    }))
}

fn opencode_projection(models: &[Model], v1: bool) -> Result<Value> {
    let mut entries = Map::new();
    for model in models.iter().filter(|model| !model.is_embedding()) {
        match opencode_model(model, v1) {
            Ok(entry) => entries.insert(model.id.clone(), entry),
            Err(_) if model.source == "platform" => continue,
            Err(err) => return Err(err),
        };
    }
    Ok(if v1 {
        json!({"provider":{"exetrouter":{
            "npm":"@ai-sdk/openai","name":"ExetRouter","env":["EXETROUTER_TOKEN"],
            "options":{"apiKey":"{env:EXETROUTER_TOKEN}"},
            "models":entries
        }}})
    } else {
        // A separate provider without canonical inheritance keeps model IDs and
        // metadata entirely sourced from the router's account-visible catalog.
        json!({"providers":{"exetrouter":{
            "name":"ExetRouter","package":"@opencode/ai/providers/openai/responses",
            "env":["EXETROUTER_TOKEN"],
            "settings":{"transport":"websocket","store":false,"compaction":{"type":"summary"}},
            "models":entries
        }}})
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn presentation_keeps_ids_and_only_reports_observed_capabilities() {
        use super::*;
        let mut model = Model::parse(&json!({"slug":"gpt-6.1-sol","display_name":"gpt-6.1-sol","supported_reasoning_levels":[{"effort":"high"}],"shell_type":"shell_command","input_modalities":["text","image"]})).unwrap();
        model.present();
        assert_eq!(model.id, "gpt-6.1-sol");
        assert_eq!(model.display_name, "GPT 6.1 Sol");
        assert_eq!(model.capabilities, ["reasoning", "tools", "image_input"]);
        assert_eq!(
            model.metadata.as_ref().unwrap()["display_name"],
            "GPT 6.1 Sol"
        );
        let mut unknown = Model::parse(&json!({"slug":"synthetic-model"})).unwrap();
        unknown.present();
        assert!(unknown.capabilities.is_empty());
        let mut no_reasoning = Model::parse(&json!({"slug":"synthetic-model","supported_reasoning_levels":[{"effort":"none"}],"shell_type":"none"})).unwrap();
        no_reasoning.present();
        assert!(no_reasoning.capabilities.is_empty());
    }
    #[test]
    fn catalog_cache_lasts_fifteen_minutes_and_rejects_unknown_or_future_times() {
        assert!(super::fresh(Some(1000), 1060));
        assert!(super::fresh(Some(1000), 1899));
        assert!(!super::fresh(Some(1000), 1900));
        assert!(!super::fresh(Some(1000), 999));
        assert!(!super::fresh(None, 1000));
    }
    use super::*;
    #[test]
    fn opencode_versions_export_their_native_shapes_with_reported_defaults() {
        let model=Model::parse(&json!({"slug":"gpt-test","display_name":"Test model","context_window":100000,
            "effective_context_window_percent":90,"auto_compact_token_limit":85000,"supported_reasoning_levels":[{"effort":"none"},{"effort":"low"},{"effort":"high"}],
            "default_reasoning_level":"low","default_reasoning_summary":"none","input_modalities":["text","image"],
            "support_verbosity":true,"default_verbosity":"low"})).unwrap();
        let v1 = opencode_v1(std::slice::from_ref(&model)).unwrap();
        let v2 = opencode_v2(std::slice::from_ref(&model)).unwrap();
        let one = &v1["provider"]["exetrouter"]["models"]["gpt-test"];
        let two = &v2["providers"]["exetrouter"]["models"]["gpt-test"];
        assert_eq!(v1["provider"]["exetrouter"]["npm"], "@ai-sdk/openai");
        assert_eq!(v1["provider"]["exetrouter"]["name"], "ExetRouter");
        assert!(v1["provider"]["exetrouter"].get("whitelist").is_none());
        assert_eq!(v2["providers"]["exetrouter"]["name"], "ExetRouter");
        assert!(v2["providers"]["exetrouter"].get("canonical").is_none());
        assert!(v1["provider"].get("openai").is_none());
        assert!(v2["providers"].get("openai").is_none());
        assert_eq!(
            one["limit"],
            json!({"context":100000,"input":85000,"output":0})
        );
        assert_eq!(one["limit"], two["limit"]);
        assert_eq!(one["modalities"]["input"], json!(["text", "image"]));
        assert_eq!(one["options"]["store"], false);
        assert_eq!(one["options"]["reasoningEffort"], "low");
        assert_eq!(one["options"]["textVerbosity"], "low");
        assert_eq!(one["variants"]["high"]["reasoningEffort"], "high");
        assert_eq!(one["variants"]["medium"]["disabled"], true);
        assert_eq!(one["variants"]["xhigh"]["disabled"], true);
        assert!(one["variants"]["none"].get("disabled").is_none());
        assert_eq!(one["reasoning"], true);
        assert!(v1.get("providers").is_none());
        assert!(one.get("capabilities").is_none());
        assert!(two["variants"].is_array());
        assert_eq!(two["capabilities"]["input"], one["modalities"]["input"]);
        assert!(v2.get("provider").is_none());
        assert!(two.get("options").is_none());
    }
    #[test]
    fn remove_ultra_from_cached_and_fresh_models_and_keep_other_efforts() {
        let levels = ["low", "medium", "high", "xhigh", "max"];
        let row = json!({
            "slug":"gpt-test", "context_window":100000, "input_modalities":["text"],
            "supported_reasoning_levels": levels.iter().copied().chain(["ultra"]).map(|effort| json!({"effort":effort})).collect::<Vec<_>>(),
            "default_reasoning_level":"ultra", "multi_agent_reasoning_effort":"ultra",
            "shell_type":"shell_command","visibility":"list","supported_in_api":true,
            "priority":1,"support_verbosity":true,"truncation_policy":{"mode":"tokens","limit":1000},
            "experimental_supported_tools":[]
        });
        let mut model = Model::parse(&row).unwrap();
        let native = codex(std::slice::from_ref(&model)).unwrap();
        assert_eq!(native["models"][0]["default_reasoning_level"], "low");
        assert!(!native.to_string().contains("ultra"));
        model.metadata = Some(row);
        model.present();
        assert!(!serde_json::to_string(&model).unwrap().contains("ultra"));
        let v1 = opencode_v1(std::slice::from_ref(&model)).unwrap();
        let v2 = opencode_v2(&[model]).unwrap();
        let variants = &v1["provider"]["exetrouter"]["models"]["gpt-test"]["variants"];
        assert!(variants.get("ultra").is_none());
        for effort in levels {
            assert_eq!(variants[effort]["reasoningEffort"], effort);
            assert!(variants[effort].get("disabled").is_none());
        }
        assert_eq!(
            v2["providers"]["exetrouter"]["models"]["gpt-test"]["variants"]
                .as_array()
                .unwrap()
                .iter()
                .map(|variant| variant["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            levels
        );
    }

    #[test]
    fn persistent_mode_has_distinct_codex_and_platform_projections() {
        let mut native = Model::parse(&json!({
            "slug": PERSISTENT_MODEL, "context_window": 1050000,
            "input_modalities": ["text"], "supported_reasoning_levels": [{"effort":"max"},{"effort":PERSISTENT_VARIANT}],
            "shell_type":"shell_command", "visibility":"list", "supported_in_api":true,
            "priority":1, "support_verbosity":true, "truncation_policy":{"mode":"tokens","limit":1000},
            "experimental_supported_tools":["clock"],
            "model_messages":{"persistent_instructions":"Synthetic mode instructions",
                "persistent_turn_budget":{"budget_seconds":86400,"refresh_interval_seconds":43200,
                    "deadline_template":"Until {{ deadline }}","instructions":"Synthetic budget"}}
        })).unwrap();
        let codex = codex(std::slice::from_ref(&native)).unwrap();
        assert_eq!(
            codex["models"][0]["supported_reasoning_levels"][1]["effort"],
            PERSISTENT_VARIANT
        );
        assert_eq!(
            codex["models"][0]["model_messages"]["persistent_turn_budget"]["budget_seconds"],
            86400
        );
        assert_eq!(
            codex["models"][0]["model_messages"],
            native.metadata.as_ref().unwrap()["model_messages"]
        );
        for fallback in [false, true] {
            native.platform_fallback = fallback;
            assert_eq!(
                opencode_model(&native, false).unwrap()["variants"],
                json!([
                    {"id":"max","settings":{"reasoningEffort":"max"}},
                    {"id":"persistent","settings":{"reasoningEffort":"disabled","reasoningSummary":"auto","include":["reasoning.encrypted_content"]}}
                ])
            );
            assert!(opencode_model(&native, true).unwrap()["variants"]
                .get(PERSISTENT_VARIANT)
                .is_none());
        }
        let mut other = native.clone();
        other.metadata.as_mut().unwrap()["supported_reasoning_levels"] = json!([{"effort":"max"}]);
        native.merge(other);
        assert_eq!(
            opencode_model(&native, false).unwrap()["variants"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let platform = Model {
            source: "platform".into(),
            ..native
        };
        assert!(opencode_model(&platform, true).unwrap()["variants"]
            .get(PERSISTENT_VARIANT)
            .is_none());
        assert_eq!(
            opencode_model(&platform, false).unwrap()["variants"][1],
            json!({"id":"persistent","settings":{"experimental":{"persistentReasoning":{"deadline":"24h"}}}})
        );
    }
    #[test]
    fn projections_keep_real_limits_and_never_invent_an_output_cap() {
        let row = json!({"slug":"a","display_name":"A","visibility":"list","context_window":100_000,"effective_context_window_percent":95,"supported_reasoning_levels":[{"effort":"high","description":"High"}],"input_modalities":["text"],"private_account":"do-not-expose"});
        let model = Model::parse(&row).unwrap();
        assert!(model
            .metadata
            .as_ref()
            .unwrap()
            .get("private_account")
            .is_none());
        assert!(codex(std::slice::from_ref(&model)).is_err());
        let profile = opencode_v2(&[model]).unwrap();
        let value = &profile["providers"]["exetrouter"]["models"]["a"];
        assert_eq!(
            value["limit"],
            json!({"context":100000,"input":95000,"output":0})
        );
        assert_eq!(value["variants"][0]["settings"]["reasoningEffort"], "high");
    }
    #[test]
    fn pool_catalog_intersects_limits_and_refuses_incompatible_protocols() {
        let row = json!({"slug":"a","display_name":"A","context_window":100_000,"supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}],"input_modalities":["text","image"],"experimental_supported_tools":[],"shell_type":"shell_command"});
        let mut left = Model::parse(&row).unwrap();
        let mut row = row.clone();
        row["context_window"] = json!(80000);
        row["input_modalities"] = json!(["text"]);
        row["supported_reasoning_levels"] = json!([{"effort":"low"}]);
        left.merge(Model::parse(&row).unwrap());
        assert_eq!(left.metadata.as_ref().unwrap()["context_window"], 80000);
        assert_eq!(
            left.metadata.as_ref().unwrap()["input_modalities"],
            json!(["text"])
        );
        row["shell_type"] = json!("default");
        left.merge(Model::parse(&row).unwrap());
        assert!(left.metadata.is_none());
        assert!(codex(std::slice::from_ref(&left)).is_err());
        assert!(opencode_v1(std::slice::from_ref(&left)).is_err());
        assert!(opencode_v2(&[left]).is_err());
    }

    #[test]
    fn optional_speed_tiers_only_advertise_entries_shared_by_every_account() {
        let row = json!({"slug":"a","context_window":500000,"shell_type":"shell_command",
            "supported_reasoning_levels":[{"effort":"low"}],"input_modalities":["text","image"],
            "experimental_supported_tools":[],"visibility":"list","supported_in_api":true,
            "priority":1,"support_verbosity":false,"truncation_policy":{"mode":"tokens","limit":10000}});
        let mut one = row.clone();
        one["additional_speed_tiers"] = json!(["fast"]);
        one["service_tiers"] = json!([{"id":"priority","name":"Fast"}]);
        let mut two = row.clone();
        two["additional_speed_tiers"] = json!(["ultrafast", "fast"]);
        two["service_tiers"] =
            json!([{"id":"ultrafast","name":"Ultrafast"},{"id":"priority","name":"Fast"}]);
        let mut malformed = row.clone();
        malformed["additional_speed_tiers"] = Value::Null;
        malformed["service_tiers"] = json!({"id":"priority"});

        for (first, second) in [(&one, &two), (&two, &one)] {
            let mut model = Model::parse(first).unwrap();
            model.merge(Model::parse(second).unwrap());
            model.present();
            assert_eq!(model.capabilities, ["reasoning", "tools", "image_input"]);
            let catalog = codex(std::slice::from_ref(&model)).unwrap();
            let metadata = &catalog["models"][0];
            assert_eq!(metadata["context_window"], 500000);
            for field in ["additional_speed_tiers", "service_tiers"] {
                assert_eq!(metadata[field], one[field]);
            }
            let profile = opencode_v2(std::slice::from_ref(&model)).unwrap();
            assert_eq!(
                profile["providers"]["exetrouter"]["models"]["a"]["limit"]["context"],
                500000
            );
            for third in [&row, &malformed] {
                let mut model = model.clone();
                model.merge(Model::parse(third).unwrap());
                model.merge(Model::parse(&two).unwrap());
                let metadata = model.metadata.unwrap();
                assert_eq!(metadata["context_window"], 500000);
                assert_eq!(metadata["additional_speed_tiers"], json!([]));
                assert_eq!(metadata["service_tiers"], json!([]));
            }
        }
    }

    #[test]
    fn experimental_context_requires_every_account_without_hiding_the_catalog() {
        let row = json!({"slug":"a","display_name":"A","visibility":"list","context_window":100000,"max_context_window":1000000,"supported_reasoning_levels":[{"effort":"low"}],"input_modalities":["text"],"experimental_supported_tools":[],"shell_type":"shell_command","supported_in_api":true,"priority":1,"support_verbosity":false,"truncation_policy":{"mode":"tokens","limit":10000},"supports_experimental_context":true});
        for support in [Some(true), Some(false), None] {
            let mut other = row.clone();
            if let Some(support) = support {
                other["supports_experimental_context"] = json!(support);
            } else {
                other
                    .as_object_mut()
                    .unwrap()
                    .remove("supports_experimental_context");
            }
            for reverse in [false, true] {
                let mut model = Model::parse(if reverse { &other } else { &row }).unwrap();
                model.merge(Model::parse(if reverse { &row } else { &other }).unwrap());
                let catalog = codex(std::slice::from_ref(&model)).unwrap();
                assert_eq!(
                    catalog["models"][0]["supports_experimental_context"],
                    support == Some(true)
                );
                assert_eq!(catalog["models"][0]["context_window"], 100000);
                assert_eq!(
                    opencode_v2(&[model]).unwrap()["providers"]["exetrouter"]["models"]["a"]
                        ["limit"]["context"],
                    100000
                );
            }
        }
    }
}
