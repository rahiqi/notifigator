use reqwest::Client;
use serde_json::json;

/// Calls an Obscura headless engine endpoint (or compatible Markdown extractor)
/// to render a URL stealthily and return clean, compact Markdown for preview/AI triage.
pub async fn unfurl_url_with_obscura(
    http: &Client,
    obscura_base_url: &str,
    target_url: &str,
) -> Result<String, String> {
    let endpoint = format!("{}/markdown", obscura_base_url.trim_end_matches('/'));
    let resp = http
        .post(&endpoint)
        .json(&json!({
            "url": target_url,
            "stealth": true,
            "timeout_ms": 8000
        }))
        .send()
        .await
        .map_err(|e| format!("Obscura request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Obscura HTTP {}", resp.status()));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid Obscura JSON: {e}"))?;

    let markdown = body
        .get("markdown")
        .or_else(|| body.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    if markdown.is_empty() {
        return Err("Obscura returned empty markdown".into());
    }

    // Keep card preview concise (first ~600 chars)
    let snippet: String = markdown.chars().take(600).collect();
    Ok(snippet)
}
