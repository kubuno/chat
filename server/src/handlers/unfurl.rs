//! Link preview (URL unfurling). The client detects a URL in a (decrypted)
//! message and asks the server to fetch its Open Graph / <title> metadata -
//! the server does the fetch so the browser avoids CORS and the page never
//! sees the user's IP.

use std::collections::HashMap;
use std::time::Duration;

use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::errors::{ChatError, ChatResult};
use crate::middleware::ChatUser;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct UnfurlQuery {
    pub url: String,
}

/// GET /unfurl?url=… - fetch Open Graph metadata for a link preview.
pub async fn unfurl(
    State(st): State<AppState>,
    _user: ChatUser,
    Query(q): Query<UnfurlQuery>,
) -> ChatResult<Json<Value>> {
    // Building a preview means the URL leaves the encrypted envelope and reaches
    // this server. An instance may refuse that trade entirely.
    if !st.instance().allow_link_previews {
        return Err(ChatError::Forbidden);
    }

    let parsed = reqwest::Url::parse(q.url.trim())
        .map_err(|_| ChatError::Validation("URL invalide".into()))?;

    // Fetch with the address checked AFTER resolution and pinned for the
    // connection (no DNS rebinding), re-checked on every redirect hop.
    let (parsed, resp) = fetch_checked(parsed).await?;

    // Only parse HTML documents.
    let is_html = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|c| c.contains("text/html") || c.contains("application/xhtml"))
        .unwrap_or(false);
    if !is_html {
        return Ok(Json(json!({ "url": parsed.to_string(), "title": null, "description": null, "image": null })));
    }

    // Read at most ~512 KB of the body (metadata lives in <head>).
    let bytes = resp.bytes().await.map_err(|e| ChatError::Validation(format!("Lecture: {e}")))?;
    let limit = bytes.len().min(512 * 1024);
    let html = String::from_utf8_lossy(&bytes[..limit]);

    let meta = extract_meta(&html);
    let title = meta.get("og:title").cloned().or_else(|| extract_title(&html));
    let description = meta.get("og:description").cloned().or_else(|| meta.get("description").cloned());
    let mut image = meta.get("og:image").cloned();
    let site = meta.get("og:site_name").cloned();

    // Resolve a relative og:image against the page URL.
    if let Some(img) = &image {
        if let Ok(abs) = parsed.join(img) {
            image = Some(abs.to_string());
        }
    }

    Ok(Json(json!({
        "url":         parsed.to_string(),
        "title":       title,
        "description": description,
        "image":       image,
        "site_name":   site,
    })))
}

const MAX_REDIRECTS: usize = 3;

/// GET `start`, following at most [`MAX_REDIRECTS`] redirects by hand so that
/// every hop is resolved, checked against [`is_forbidden_ip`] and pinned.
/// Returns the final URL with its response.
async fn fetch_checked(start: reqwest::Url) -> ChatResult<(reqwest::Url, reqwest::Response)> {
    let mut url = start;
    for _ in 0..=MAX_REDIRECTS {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(ChatError::Validation("Schéma non supporté".into()));
        }
        let host = url.host_str().unwrap_or("").to_lowercase();
        let port = url.port_or_known_default().unwrap_or(80);
        let addrs = resolve_public(&host, port).await?;
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("KubunoChat/0.1 (+link-preview)");
        // A literal IP needs no pinning; a name is pinned to the vetted addresses.
        if host.parse::<std::net::IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(&host, &addrs);
        }
        let client = builder.build().map_err(|e| ChatError::Internal(anyhow::anyhow!(e)))?;
        let resp = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| ChatError::Validation(format!("Récupération impossible: {e}")))?;
        if resp.status().is_redirection() {
            let next = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|l| url.join(l).ok());
            match next {
                Some(n) => {
                    url = n;
                    continue;
                }
                None => return Err(ChatError::Validation("Redirection invalide".into())),
            }
        }
        return Ok((url, resp));
    }
    Err(ChatError::Validation("Trop de redirections".into()))
}

/// Resolve `host` and refuse it if the name is internal or ANY resolved
/// address is private/loopback/link-local/CGNAT. Returns the vetted addresses.
async fn resolve_public(host: &str, port: u16) -> ChatResult<Vec<std::net::SocketAddr>> {
    if host.is_empty() || host == "localhost" || host.ends_with(".local") || host.ends_with(".internal") {
        return Err(ChatError::Forbidden);
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<std::net::SocketAddr> = if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        vec![std::net::SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((bare, port))
            .await
            .map_err(|e| ChatError::Validation(format!("Résolution impossible: {e}")))?
            .collect()
    };
    if addrs.is_empty() || addrs.iter().any(|a| is_forbidden_ip(a.ip())) {
        return Err(ChatError::Forbidden);
    }
    Ok(addrs)
}

/// `true` for any address a link preview must never reach: loopback, private,
/// link-local, CGNAT (100.64/10), unspecified, multicast, broadcast, benchmark
/// and documentation ranges, IPv6 unique-local/link-local, and IPv4-mapped forms.
pub fn is_forbidden_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
                || (o[0] == 198 && (o[1] & 0xFE) == 18)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xFE00) == 0xFC00
                || (seg[0] & 0xFFC0) == 0xFE80
                || (seg[0] == 0x2001 && seg[1] == 0x0db8)
                // NAT64 / 6to4 can embed a private IPv4 address.
                || (seg[0] == 0x0064 && seg[1] == 0xff9b)
                || seg[0] == 0x2002
        }
    }
}

/// Extract `property`/`name` → `content` for every <meta> tag (attribute order
/// agnostic, no external HTML parser).
fn extract_meta(html: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut i = 0;
    while let Some(pos) = html[i..].find("<meta") {
        let start = i + pos;
        let end = html[start..].find('>').map(|e| start + e + 1).unwrap_or(html.len());
        let tag = &html[start..end];
        let key = attr(tag, "property").or_else(|| attr(tag, "name"));
        let content = attr(tag, "content");
        if let (Some(k), Some(c)) = (key, content) {
            map.entry(k.to_lowercase()).or_insert(c);
        }
        i = end;
        if i >= html.len() {
            break;
        }
    }
    map
}

/// Read an attribute value from a single tag (handles ' and ").
fn attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!(" {name}={quote}");
        if let Some(p) = tag.find(&pat) {
            let rest = &tag[p + pat.len()..];
            if let Some(e) = rest.find(quote) {
                return Some(html_decode(rest[..e].trim()));
            }
        }
    }
    None
}

fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_lowercase();
    let start = lower.find("<title")?;
    let gt = lower[start..].find('>')? + start + 1;
    let end = lower[gt..].find("</title>")? + gt;
    let t = html_decode(html[gt..end].trim());
    if t.is_empty() { None } else { Some(t) }
}

fn html_decode(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::is_forbidden_ip;

    fn bad(s: &str) -> bool {
        is_forbidden_ip(s.parse().unwrap())
    }

    #[test]
    fn internal_addresses_are_forbidden() {
        for a in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.133", "169.254.169.254", "100.64.0.1",
            "100.127.255.254", "0.0.0.0", "0.1.2.3", "224.0.0.1", "255.255.255.255", "198.18.0.1",
            "::1", "::", "fe80::1", "fc00::1", "fd12:3456::1", "::ffff:10.0.0.1", "::ffff:127.0.0.1",
            "2002:c0a8:0101::1", "64:ff9b::a00:1",
        ] {
            assert!(bad(a), "{a} must be forbidden");
        }
    }

    #[test]
    fn public_addresses_are_allowed() {
        for a in ["93.184.216.34", "8.8.8.8", "100.63.0.1", "100.128.0.1", "2606:4700:4700::1111", "::ffff:8.8.8.8"] {
            assert!(!bad(a), "{a} must be allowed");
        }
    }
}
