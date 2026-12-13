//! Last-resort page fetch with no provider: plain HTTP, HTML turned into text.

use crate::providers::Page;
use std::net::IpAddr;

const MAX_BYTES: usize = 5 * 1024 * 1024;

/// Only public http(s) addresses. Blocks localhost, private ranges and
/// link-local, so a page can't make the agent read the local network.
pub async fn check_url(raw: &str) -> Result<(), String> {
    let url = url::Url::parse(raw).map_err(|e| format!("bad URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are allowed".into());
    }
    let host = url.host_str().ok_or("URL has no host")?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<IpAddr> = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| format!("cannot resolve {host}: {e}"))?
            .map(|a| a.ip())
            .collect(),
    };
    if addrs.is_empty() || addrs.iter().any(|ip| is_private(*ip)) {
        return Err(format!("{host} is a private or local address; refused"));
    }
    Ok(())
}

pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64 // CGNAT
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            v.is_loopback() || v.is_unspecified()
                || (v.segments()[0] & 0xfe00) == 0xfc00 // unique local
                || (v.segments()[0] & 0xffc0) == 0xfe80 // link local
        }
    }
}

pub async fn fetch(http: &reqwest::Client, url: &str) -> Result<Page, String> {
    let res = http
        .get(url)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5",
        )
        .send()
        .await
        .map_err(|e| format!("network: {e}"))?;
    // Redirects are followed by reqwest; re-check where we ended up.
    check_url(res.url().as_str()).await?;
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status().as_u16()));
    }
    let ctype = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ctype.contains("pdf") || ctype.starts_with("image/") || ctype.starts_with("video/") {
        return Err(format!(
            "{ctype} is not text; use a provider that extracts it"
        ));
    }
    let bytes = res.bytes().await.map_err(|e| format!("network: {e}"))?;
    let bytes = &bytes[..bytes.len().min(MAX_BYTES)];
    if ctype.contains("html") || ctype.is_empty() {
        let html = String::from_utf8_lossy(bytes);
        let title = title_of(&html);
        let text =
            html2text::from_read(bytes, 100).map_err(|e| format!("cannot read HTML: {e}"))?;
        Ok(Page {
            url: url.into(),
            title,
            content: text,
        })
    } else {
        Ok(Page {
            url: url.into(),
            title: None,
            content: String::from_utf8_lossy(bytes).into_owned(),
        })
    }
}

fn title_of(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = lower[start..].find('>')? + start + 1;
    let close = lower[open_end..].find("</title>")? + open_end;
    let t = html[open_end..close]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!t.is_empty()).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_local_targets() {
        for u in [
            "http://127.0.0.1/",
            "http://localhost:8080/",
            "http://10.1.2.3/",
            "http://[::1]/",
            "http://169.254.169.254/latest/meta-data",
            "file:///etc/passwd",
        ] {
            assert!(check_url(u).await.is_err(), "{u} should be refused");
        }
    }

    #[test]
    fn reads_title() {
        assert_eq!(
            title_of("<html><TITLE> A  b </TITLE>").as_deref(),
            Some("A b")
        );
        assert_eq!(title_of("<p>none</p>"), None);
    }
}
