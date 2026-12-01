use std::collections::HashSet;

use anyhow::{bail, Result};
use serde::Deserialize;

/// One public page of the import corpus, validated and with its URL in canonical form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePage {
    /// Canonical HTTPS URL of the page.
    pub url: String,
    /// Page title.
    pub title: String,
    /// BCP 47 language tag of the page text.
    pub language: String,
    /// RFC 3339 time the page was fetched.
    pub fetched_at: String,
    /// Sections of the page in reading order.
    pub sections: Vec<PageSection>,
    /// Product models the page describes; each must already exist as a `Product` node.
    pub product_models: Vec<String>,
}

/// One headed section of a [`SitePage`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSection {
    /// Section heading; may be empty for text before the first heading.
    pub heading: String,
    /// Section text; never blank.
    pub text: String,
    /// Products described by this section in addition to any listed for the whole page.
    #[serde(default)]
    pub product_models: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPage {
    url: String,
    title: String,
    language: String,
    fetched_at: String,
    sections: Vec<PageSection>,
    #[serde(default)]
    product_models: Vec<String>,
}

const MAX_REPORTED_ERRORS: usize = 50;

/// Parses and validates a whole JSONL corpus, one page object per non-blank line.
///
/// # Errors
///
/// Returns an error listing the line number and reason of every invalid line (up to 50) when any
/// line fails to parse or validate, when two lines share a canonical URL, or when the corpus holds
/// no page.
pub fn parse_pages(jsonl: &str) -> Result<Vec<SitePage>> {
    let mut pages = Vec::new();
    let mut errors = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    for (index, line) in jsonl.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let line_no = index + 1;
        match parse_line(line) {
            Ok(page) if !seen_urls.insert(page.url.clone()) => {
                errors.push(format!("line {line_no}: duplicate url {}", page.url));
            }
            Ok(page) => pages.push(page),
            Err(err) => errors.push(format!("line {line_no}: {err:#}")),
        }
    }
    if !errors.is_empty() {
        let shown = errors.len().min(MAX_REPORTED_ERRORS);
        bail!(
            "invalid pages file: {} invalid line(s); nothing was written\n{}",
            errors.len(),
            errors[..shown].join("\n")
        );
    }
    if pages.is_empty() {
        bail!("invalid pages file: no page; nothing was written");
    }
    Ok(pages)
}

fn parse_line(line: &str) -> Result<SitePage> {
    let raw: RawPage = serde_json::from_str(line)?;
    let url = canonical_https_url(&raw.url)?;
    if raw.title.trim().is_empty() {
        bail!("title is blank");
    }
    if !is_language_tag(&raw.language) {
        bail!("language {:?} is not a BCP 47 tag", raw.language);
    }
    if let Err(err) = chrono::DateTime::parse_from_rfc3339(&raw.fetched_at) {
        bail!("fetched_at {:?} is not RFC 3339: {err}", raw.fetched_at);
    }
    if raw.sections.is_empty() {
        bail!("sections is empty");
    }
    if let Some(index) = raw.sections.iter().position(|s| s.text.trim().is_empty()) {
        bail!("sections[{index}].text is blank");
    }
    validate_models(&raw.product_models)?;
    for section in &raw.sections {
        validate_models(&section.product_models)?;
    }
    Ok(SitePage {
        url,
        title: raw.title,
        language: raw.language,
        fetched_at: raw.fetched_at,
        sections: raw.sections,
        product_models: raw.product_models,
    })
}

fn canonical_https_url(raw: &str) -> Result<String> {
    let url = url::Url::parse(raw).map_err(|err| anyhow::anyhow!("url {raw:?}: {err}"))?;
    if url.scheme() != "https" || url.host_str().is_none_or(str::is_empty) {
        bail!("url {raw:?} is not an https URL with a host");
    }
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        bail!("url {raw:?} must not carry a fragment or credentials");
    }
    Ok(url.to_string())
}

fn validate_models(models: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for model in models {
        if model.trim().is_empty() || model.trim() != model {
            bail!("product_models entry {model:?} is blank or has surrounding whitespace");
        }
        if !seen.insert(model) {
            bail!("product_models lists {model:?} twice");
        }
    }
    Ok(())
}

fn is_language_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let primary = parts.next().unwrap_or_default();
    (2..=3).contains(&primary.len())
        && primary.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

#[cfg(test)]
mod tests;
