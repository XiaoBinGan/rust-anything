//! The risk table in `docs/how-it-works.md` lists every title `src/risks.rs` can emit, with the
//! severity it scores: a risk added to the code without a row (the three Swift risks were) fails here.

use std::collections::BTreeMap;

/// `title -> severity` from the `title()` and `severity()` match arms of `src/risks.rs`.
fn code_titles() -> BTreeMap<String, String> {
    let src =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/risks.rs")).unwrap();
    // `Self::Name => "Title"` inside `pub fn title`.
    let titles_part = src
        .split("pub fn title(self)")
        .nth(1)
        .and_then(|rest| rest.split("pub fn guidance(self)").next())
        .unwrap();
    let mut names_to_titles = BTreeMap::new();
    for line in titles_part.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Self::")
            && let Some((name, title)) = rest.split_once(" => \"")
        {
            names_to_titles.insert(
                name.to_string(),
                title
                    .trim_end_matches(',')
                    .trim_end_matches('"')
                    .to_string(),
            );
        }
    }
    // The severity of each name, from `pub fn severity(self)`: arms group names with `|`.
    let severity_part = src
        .split("pub fn severity(self)")
        .nth(1)
        .and_then(|rest| rest.split("pub fn title(self)").next())
        .unwrap();
    let mut severities = BTreeMap::new();
    let mut pending: Vec<String> = Vec::new();
    for token in severity_part.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')) {
        if let Some(name) = token.strip_prefix("Self::") {
            pending.push(name.to_string());
        } else if let Some(level) = token.strip_prefix("Severity::") {
            for name in pending.drain(..) {
                severities.insert(name, level.to_ascii_lowercase());
            }
        }
    }
    names_to_titles
        .into_iter()
        .map(|(name, title)| {
            let severity = severities.get(&name).cloned().unwrap_or_default();
            (title, severity)
        })
        .collect()
}

fn doc_titles() -> BTreeMap<String, String> {
    let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/how-it-works.md"))
        .unwrap();
    let table = doc
        .split("| Risk | Severity | Where it bites |")
        .nth(1)
        .expect("the risk table is in docs/how-it-works.md");
    table
        .lines()
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .filter_map(|l| {
            let cells: Vec<&str> = l.split('|').map(str::trim).collect();
            Some((cells.get(1)?.to_string(), cells.get(2)?.to_string()))
        })
        .collect()
}

#[test]
fn the_risk_table_and_src_risks_agree_on_titles_and_severities() {
    let code = code_titles();
    let doc = doc_titles();
    let missing: Vec<&String> = code.keys().filter(|t| !doc.contains_key(*t)).collect();
    let extra: Vec<&String> = doc.keys().filter(|t| !code.contains_key(*t)).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "docs/how-it-works.md is missing {missing:?} and lists {extra:?} that src/risks.rs does not have"
    );
    for (title, severity) in &code {
        assert_eq!(
            doc[title], *severity,
            "`{title}` is scored `{severity}` in src/risks.rs"
        );
    }
    // The prose gives the count.
    let prose =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/how-it-works.md"))
            .unwrap();
    assert!(
        prose.contains(&format!("the same {} titles", code.len())),
        "the paragraph under the table must say `the same {} titles`",
        code.len()
    );
}
