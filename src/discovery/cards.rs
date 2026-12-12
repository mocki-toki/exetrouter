//! Only links from the public index can become requests. A project's private
//! model IDs are never used to construct URLs or sent to the documentation site.
use super::{public_id, Contract, EFFORTS, MAX_MODELS};
use crate::Result;
use std::collections::BTreeSet;

pub(super) fn index(body: &str) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    if !body.starts_with("# Models\n") {
        return Err("unrecognized model index".into());
    }
    for line in body.lines().filter(|s| s.starts_with("- [")) {
        let Some((_, link)) = line.split_once("](/api/docs/models/") else {
            continue;
        };
        let (id, _) = link.split_once(".md)").ok_or("invalid model link")?;
        if !public_id(id) {
            return Err("invalid model link".into());
        }
        // Open-weight deployments and separately approved configurations
        // are outside the ordinary hosted Responses adapter.
        if id == "all"
            || id.starts_with("gpt-oss-")
            || id.ends_with("-cyber")
            || id.ends_with("-healthcare")
        {
            continue;
        }
        ids.insert(id.to_owned());
        if ids.len() > MAX_MODELS {
            return Err("public model index too large".into());
        }
    }
    if ids.is_empty() {
        return Err("empty public model index".into());
    }
    Ok(ids)
}

fn section<'a>(body: &'a str, heading: &str) -> Result<&'a str> {
    let mut sections = body
        .split("\n## ")
        .skip(1)
        .filter_map(|s| s.strip_prefix(heading)?.strip_prefix('\n'));
    let text = sections.next().ok_or("missing model section")?;
    if sections.next().is_some() {
        return Err("duplicate model section".into());
    }
    Ok(text)
}

fn unique<'a>(body: &'a str, prefix: &str) -> Result<Option<&'a str>> {
    let mut fields = body.lines().filter_map(|line| line.strip_prefix(prefix));
    let value = fields.next();
    if fields.next().is_some() {
        return Err("ambiguous model field".into());
    }
    Ok(value)
}

fn number(s: &str) -> Result<u64> {
    if s.is_empty()
        || s.len() > 12
        || !s.split(',').enumerate().all(|(i, part)| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (if i == 0 {
                    !s.contains(',') || part.len() <= 3
                } else {
                    part.len() == 3
                })
        })
    {
        return Err("invalid model limit".into());
    }
    Ok(s.replace(',', "").parse()?)
}

fn limit(body: &str, suffix: &str) -> Result<u64> {
    let mut limits = body
        .lines()
        .filter_map(|s| s.strip_prefix("- ")?.strip_suffix(suffix));
    let n = number(limits.next().ok_or("missing model limit")?)?;
    if limits.next().is_some() {
        return Err("ambiguous model limit".into());
    }
    Ok(n)
}

// Only explicit lists may supply client options. Never copy prose, arbitrary
// tokens or a guessed default from a similarly named model.
fn efforts(intro: &str) -> Option<(Vec<String>, Option<String>)> {
    let text = intro.replace('`', "").to_ascii_lowercase();
    let list = [
        "reasoning.effort supports",
        "reasoning.effort:",
        "reasoning#reasoning-effort), choose",
    ]
    .into_iter()
    .find_map(|prefix| text.split_once(prefix).map(|(_, rest)| rest))?;
    let list = list.split_once('.')?.0;
    let mut levels: Vec<String> = Vec::new();
    let mut default = None;
    for word in list.split(|c: char| c.is_whitespace() || c == ',' || c == ':') {
        match word {
            "" | "and" | "or" => {}
            "(default)" if default.is_none() => default = Some(levels.last()?.clone()),
            name if EFFORTS.contains(&name) && !levels.iter().any(|e| e == name) => {
                levels.push(name.to_owned())
            }
            _ => return None,
        }
    }
    (!levels.is_empty()).then_some((levels, default))
}

/// `None` means explicitly incompatible; an error leaves the previous
/// contract in place instead of interpreting broken markup as a withdrawal.
pub(super) fn card(id: &str, body: &str, prior: Option<&Contract>) -> Result<Option<Contract>> {
    let intro = body.split_once("\n## ").ok_or("invalid model card")?.0;
    if unique(intro, "Model ID: ")?.and_then(|s| s.strip_prefix('`')?.strip_suffix('`')) != Some(id)
    {
        return Err("model card identity mismatch".into());
    }
    if let Some(status) = unique(intro, "Status: ")? {
        match status {
            "Deprecated" | "Retired" | "Legacy" => return Ok(None),
            "Active" | "Generally available" => (),
            _ => return Err("unknown model status".into()),
        }
    }
    let endpoints = section(body, "Endpoints")?;
    let responses = unique(endpoints, "| Responses | `v1/responses` | ")?;
    let embeddings = unique(endpoints, "| Embeddings | `v1/embeddings` | ")?;
    let details = section(body, "Model details")?;
    let inputs = unique(details, "- Input modalities: ")?.ok_or("missing model input")?;
    if !inputs.split(',').any(|s| s.trim() == "text") {
        return Ok(None);
    }
    match (responses, embeddings) {
        (Some("Not supported |"), Some("Supported |")) => return Ok(Some(Contract::Embeddings)),
        (Some("Not supported |"), Some("Not supported |")) => return Ok(None),
        (Some("Supported |"), None | Some("Not supported |")) => {}
        _ => return Err("unknown model endpoint contract".into()),
    }
    let features = section(body, "Supported features")?;
    if !features.lines().any(|s| s.starts_with("- ")) {
        return Err("unrecognized model features".into());
    }
    if unique(details, "- Output modalities: ")?.ok_or("missing model output")? != "text"
        || !features.lines().any(|s| s == "- streaming")
        || !features.lines().any(|s| s == "- function_calling")
    {
        return Ok(None);
    }
    let context = limit(details, " context window")?;
    let output = limit(details, " max output tokens")?;
    let input = unique(details, "- Maximum input tokens: ")?
        .map(number)
        .transpose()?
        .unwrap_or(context.saturating_sub(output));
    let mut levels = Vec::new();
    let mut default = None;
    let mut verbosity = false;
    if let Some(Contract::Responses {
        efforts,
        default_effort,
        verbosity: known,
        ..
    }) = prior
    {
        levels.clone_from(efforts);
        default.clone_from(default_effort);
        verbosity = *known;
    }
    if let Some((options, stated)) = efforts(intro) {
        default = stated.or_else(|| default.filter(|e| options.contains(e)));
        levels = options;
    }
    let model = Contract::Responses {
        context,
        input,
        output,
        image: inputs.split(',').any(|s| s.trim() == "image"),
        efforts: levels,
        default_effort: default,
        verbosity,
    };
    if !model.valid() {
        return Err("invalid model contract".into());
    }
    Ok(Some(model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEXT: &str = r#"# New
Model ID: `new-standard`
Reasoning.effort supports: low, medium (default), high and xhigh.
A private-description-canary should be discarded.

## Model details
- Input modalities: text, image, audio
- Output modalities: text
- 1,000,000 context window
- Maximum input tokens: 900,000
- 80,000 max output tokens
## Endpoints
| Responses | `v1/responses` | Supported |
## Supported features
- streaming
- function_calling
## Other features
- not_a_supported_feature
"#;

    #[test]
    fn exact_public_links_only_no_account_derived_paths() {
        let index_page = "# Models\n- [New](/api/docs/models/new-standard.md): OK\n- [New](/api/docs/models/new-standard.md): OK\n- [Special](/api/docs/models/new-standard-healthcare.md)\n- [Ignored](https://other.example.com/model.md)\n";
        assert_eq!(
            index(index_page).unwrap(),
            BTreeSet::from(["new-standard".into()])
        );
        for bad in ["../other", "x%2fother", "x?secret", "/x", "x#other", ""] {
            assert!(index(&index_page.replace("new-standard", bad)).is_err());
        }
        let oversized: String = (0..=MAX_MODELS)
            .map(|i| format!("- [x](/api/docs/models/new-{i}.md)\n"))
            .collect();
        assert!(index(&format!("# Models\n{oversized}")).is_err());
    }

    #[test]
    fn card_requires_streaming_text_tools_and_sanitizes_exported_options() {
        let parse = |text: &str| card("new-standard", text, None);
        let spec = parse(TEXT).unwrap().unwrap();
        let meta = spec.metadata("new-standard").unwrap();
        assert_eq!(meta["input_modalities"], json!(["text", "image"]));
        assert_eq!(meta["auto_compact_token_limit"], 900000);
        assert_eq!(meta["max_output_tokens"], 80000);
        assert_eq!(meta["default_reasoning_level"], "medium");
        assert_eq!(meta["supported_reasoning_levels"][3]["effort"], "xhigh");
        assert!(!meta.to_string().contains("canary"));
        for changed in [
            TEXT.replace("- streaming\n", ""),
            TEXT.replace("- function_calling\n", ""),
            TEXT.replace("text, image, audio", "audio"),
            TEXT.replace("- Output modalities: text", "- Output modalities: image"),
            TEXT.replace("# New", "# New\nStatus: Deprecated"),
        ] {
            assert_eq!(parse(&changed).unwrap(), None);
        }
        for bad in [
            TEXT.replace("new-standard", "new-other"),
            TEXT.replace("1,000,000", "1,0,000"),
            TEXT.replace("80,000 max", "0 max"),
            TEXT.replace("- 1,000,000", "- 1,000,000 context window\n- 1,000,000"),
            TEXT.replace("## Supported features", "## Unsupported features"),
            TEXT.replace("v1/responses", "v1/completions"),
        ] {
            assert!(parse(&bad).is_err());
        }
        let unknown =
            parse(&TEXT.replace("low, medium (default), high and xhigh", "arbitrary, high"))
                .unwrap()
                .unwrap()
                .metadata("new-standard")
                .unwrap();
        assert_eq!(unknown["supported_reasoning_levels"], json!([]));
        assert!(unknown["default_reasoning_level"].is_null());
    }
}
