//! Public Standard token pricing only. Ignore Fast, Batch, fine-tuning, tool,
//! image and cache-write tables even if they contain the same model IDs.
use super::{public_id, Rates, MAX_PRICES};
use crate::Result;
use std::collections::BTreeMap;

const LONG: &str = "| Model | Short context input | Short context output | Short context cached input | Short context 30m write | Short context 12h write | Long context input | Long context output | Long context cached input | Long context 30m write | Long context 12h write |";
const FLAT: &str = "| Model | Input | Output | Cached input |";
const GROUP: &str = "| Category | Model | Input | Output | Cached input | 30m write | 12h write |";

// USD / million tokens -> nanodollars / token. No binary floats or rounding.
fn amount(s: &str) -> Result<i64> {
    let raw = s.strip_prefix('$').ok_or("invalid token rate")?;
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || whole.len() > 7
        || fraction.len() > 3
        || raw.ends_with('.')
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err("invalid token rate".into());
    }
    let rate = format!("{whole}{fraction:0<3}").parse::<i64>()?;
    if !(1..=1_000_000_000).contains(&rate) {
        return Err("invalid token rate".into());
    }
    Ok(rate)
}

fn triple(fields: &[&str]) -> Result<[i64; 3]> {
    let input = amount(fields[0])?;
    let output = amount(fields[1])?;
    let cached = if fields[2] == "-" {
        input
    } else {
        amount(fields[2])?
    };
    if cached > input {
        return Err("invalid cached rate".into());
    }
    Ok([input, output, cached])
}

pub(super) fn parse(text: &str) -> Result<BTreeMap<String, Rates>> {
    let mut rates = BTreeMap::new();
    let mut lines = text.lines().map(str::trim).peekable();
    let mut million = false;
    let mut next_standard = false;
    let mut section = "";
    let mut primary = false;
    while let Some(line) = lines.next() {
        if line.is_empty() {
            continue;
        }
        // A Standard label belongs only to its immediately following heading.
        // Do not let an unknown/new tier or unit inherit a previous label.
        let standard = std::mem::take(&mut next_standard);
        match line {
            s if s.starts_with("Prices per ") => {
                million = s == "Prices per 1M tokens.";
                section = "";
                continue;
            }
            "Standard" => {
                next_standard = million;
                section = "";
                continue;
            }
            heading if heading.starts_with('#') => {
                section = if standard { heading } else { "" };
                continue;
            }
            LONG | FLAT if section == "### Standard pricing data" => primary = true,
            GROUP if section == "### Grouped Pricing Table data" => (),
            _ => {
                section = "";
                continue;
            }
        }
        let separator = lines.next().ok_or("truncated pricing table")?;
        if !separator.starts_with("| ---") {
            return Err("unrecognized pricing table".into());
        }
        let mut rows = 0;
        while lines.peek().is_some_and(|s| s.starts_with('|')) {
            let row = lines.next().unwrap();
            let columns: Vec<_> = row
                .strip_prefix('|')
                .and_then(|s| s.strip_suffix('|'))
                .ok_or("invalid pricing row")?
                .split('|')
                .map(str::trim)
                .collect();
            let (id, short, long) = match (line, columns.as_slice()) {
                (LONG, [id, i, o, c, _, _, li, lo, lc, _, _]) => {
                    let id = id.strip_suffix(" (<272K context length)").unwrap_or(id);
                    (id, triple(&[i, o, c])?, triple(&[li, lo, lc])?)
                }
                (FLAT, [id, i, o, c]) | (GROUP, ["ChatGPT", id, i, o, c, _, _]) => {
                    let r = triple(&[i, o, c])?;
                    (*id, r, r)
                }
                (GROUP, ["Embedding", id, i, "-", "-", _, _]) => {
                    let input = amount(i)?;
                    (*id, [input, 0, input], [input, 0, input])
                }
                (GROUP, [_, _, _, _, _, _, _]) => continue,
                _ => return Err("invalid pricing columns".into()),
            };
            let [a, b, c] = short;
            let [d, e, f] = long;
            if !public_id(id)
                || rates.insert(id.to_owned(), [a, b, c, d, e, f]).is_some()
                || rates.len() > MAX_PRICES
            {
                return Err("invalid or duplicate model price".into());
            }
            rows += 1;
        }
        if rows == 0 {
            return Err("empty pricing table".into());
        }
    }
    if !primary || rates.is_empty() {
        return Err("missing Standard prices".into());
    }
    Ok(rates)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standard_tables_are_scoped_exact_and_never_blend_other_tiers() {
        let doc = format!(
            "Prices per 1M tokens.\nStandard\n### Standard pricing data\n{LONG}\n| --- |\n\
             | next (<272K context length) | $2.50 | $15 | $0.125 | $4 | $8 | $5 | $22.50 | $0.25 | $8 | $16 |\n\n\
             {FLAT}\n| --- |\n| plain | $1 | $2 | - |\n\n\
             Fast\n### Fast pricing data\n{FLAT}\n| --- |\n| plain | $8 | $20 | $1 |\n\n\
             Standard\n### Grouped Pricing Table data\n{GROUP}\n| --- |\n\
             | Embedding | vectors | $0.015 | - | - | - | - |\n\
             | ChatGPT | chat | $3 | $10 | $0.20 | - | - |\n\
             | Moderation | safe | Free | - | - | - | - |\n"
        );
        let prices = parse(&doc).unwrap();
        assert_eq!(prices.len(), 4);
        assert_eq!(prices["next"], [2500, 15000, 125, 5000, 22500, 250]);
        assert_eq!(prices["plain"], [1000, 2000, 1000, 1000, 2000, 1000]);
        assert_eq!(prices["vectors"], [15, 0, 15, 15, 0, 15]);
        assert_eq!(prices["chat"], [3000, 10000, 200, 3000, 10000, 200]);
        for bad in [
            "$0.0001",
            "$-1",
            "$1e3",
            "€5",
            "$",
            "$0",
            "$5.5.5",
            "$100000000",
        ] {
            assert!(parse(&doc.replace("$0.125", bad)).is_err());
        }
        assert!(parse(&doc.replace("plain", "next")).is_err());
        assert!(parse(&doc.replace("plain", "x'bad")).is_err());
        assert!(parse(&doc.replace("Standard", "Batch")).is_err());
        assert!(parse(&doc.replace("1M tokens", "1K tokens")).is_err());
        assert!(parse(&doc.replace("Standard\n", "Standard\nNew tier\n")).is_err());
    }
}
