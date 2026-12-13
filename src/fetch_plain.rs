//! Last-resort page fetch with no provider: plain HTTP, HTML turned into text.

use crate::providers::Page;
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::{Host, Url};

const MAX_REDIRECTS: usize = 5;

// A single hop. Neither the proxy environment nor a second DNS lookup
// gets to choose a different address after the policy check.
pub struct Target {
    url: Url,
    addresses: Vec<SocketAddr>,
}

struct Pins(Vec<SocketAddr>);
impl Resolve for Pins {
    fn resolve(&self, _: Name) -> Resolving {
        let addresses: Addrs = Box::new(self.0.clone().into_iter());
        Box::pin(async move { Ok(addresses) })
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && matches!((b, c), (0, 0) | (88, 99)))
                || (a == 198 && matches!(b, 18 | 19))
                || ip.octets() == [168, 63, 129, 16])
        }
        IpAddr::V6(ip) => {
            // Require global unicast, excluding special-purpose, documentation
            // and transition prefixes (including embedded IPv4).
            let [a, b, ..] = ip.segments();
            (0x2000..0x4000).contains(&a)
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && a != 0x2002
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

fn checked(url: Url, addresses: Vec<SocketAddr>) -> Result<Target, String> {
    if addresses.is_empty() || !addresses.iter().all(|addr| public(addr.ip())) {
        return Err("destination is not a public address".into());
    }
    Ok(Target { url, addresses })
}

pub async fn check_url(raw: &str) -> Result<Target, String> {
    let url = Url::parse(raw).map_err(|_| "invalid URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("expected an HTTP(S) URL without credentials".into());
    }
    let port = url.port_or_known_default().ok_or("URL has no port")?;
    let addresses = match url.host().ok_or("URL has no host")? {
        Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
        Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
        Host::Domain(host) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| "cannot resolve destination")?
            .collect(),
    };
    checked(url, addresses)
}

pub async fn fetch(mut target: Target) -> Result<Page, String> {
    // A downstream redirect can contain signed query parameters. Preserve
    // the caller's URL, not a URL minted by the remote server.
    let original = target.url.clone();
    for redirects in 0..=MAX_REDIRECTS {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .dns_resolver(std::sync::Arc::new(Pins(target.addresses)))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("stillseek/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| "cannot build direct client")?;
        let res = client
            .get(target.url.clone())
            .header(
                "Accept",
                "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5",
            )
            .send()
            .await
            .map_err(|_| "direct HTTP request failed")?;
        if !matches!(res.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return page(res, original).await;
        }
        if redirects == MAX_REDIRECTS {
            break;
        }
        let location = res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing redirect URL")?;
        let next = target
            .url
            .join(location)
            .map_err(|_| "invalid redirect URL")?;
        if target.url.scheme() == "https" && next.scheme() != "https" {
            return Err("unsafe redirect scheme".into());
        }
        drop(res);
        target = check_url(next.as_str()).await?;
    }
    Err("too many redirects".into())
}

async fn page(res: reqwest::Response, url: Url) -> Result<Page, String> {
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
    let data = crate::body::read(res, None)
        .await
        .map_err(|_| "cannot read response within 5 MiB")?;
    // Keep synchronous HTML conversion off the async executor.
    tokio::task::spawn_blocking(move || {
        let raw = String::from_utf8_lossy(&data);
        let (title, content) = if ctype.contains("html") || ctype.is_empty() {
            (
                title_of(&raw),
                html2text::from_read(&data[..], 100).map_err(|_| "cannot read HTML")?,
            )
        } else {
            (None, raw.into_owned())
        };
        Ok(Page {
            url: url.to_string(),
            title,
            content,
        })
    })
    .await
    .map_err(|_| "page conversion failed")?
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
            "http://user:pass@93.184.216.34/",
            "http://[::ffff:127.0.0.1]/",
            "http://[64:ff9b::7f00:1]/",
            "http://[2002:7f00:1::]/",
            "http://100.64.0.1/",
            "http://224.0.0.1/",
            "http://192.0.2.1/",
            "http://168.63.129.16/",
            "http://0/",
            "http://2130706433/",
        ] {
            assert!(check_url(u).await.is_err(), "{u} should be refused");
        }
    }

    #[test]
    fn every_answer_must_be_public() {
        let url = Url::parse("https://docs.example").unwrap();
        let v4 = "93.184.216.34:443".parse().unwrap();
        let v6 = "[2606:4700:4700::1111]:443".parse().unwrap();
        assert!(checked(url.clone(), vec![v4, v6]).is_ok());
        assert!(checked(url.clone(), vec![]).is_err());
        assert!(checked(url, vec![v4, "[::1]:443".parse().unwrap()]).is_err());
    }

    #[tokio::test]
    async fn pinned_host_is_preserved_and_private_redirects_are_never_contacted() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{header, path},
        };
        let server = MockServer::start().await;
        let trap = MockServer::start().await;
        let host = format!("docs.invalid:{}", server.address().port());
        Mock::given(path("/"))
            .and(header("host", host.as_str()))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", trap.uri()))
            .expect(1)
            .mount(&server)
            .await;
        // Only the fixture can manufacture a local first hop.
        let target = Target {
            url: Url::parse(&format!("http://{host}/")).unwrap(),
            addresses: vec![*server.address()],
        };
        assert_eq!(
            fetch(target).await.unwrap_err(),
            "destination is not a public address"
        );
        assert!(trap.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn pinned_direct_fetch_converts_html_and_refuses_oversized_text() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let server = MockServer::start().await;
        let target = |path: &str| Target {
            url: Url::parse(&format!(
                "http://docs.invalid:{}{path}",
                server.address().port()
            ))
            .unwrap(),
            addresses: vec![*server.address()],
        };
        Mock::given(path("/page"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw("<title>Example</title><p>A small article.</p>", "text/html"),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/large"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("a".repeat(crate::body::MAX_BYTES + 1)),
            )
            .expect(1)
            .mount(&server)
            .await;
        let page = fetch(target("/page")).await.unwrap();
        assert_eq!(page.title.as_deref(), Some("Example"));
        assert!(page.content.contains("A small article."));
        assert!(fetch(target("/large")).await.unwrap_err().contains("5 MiB"));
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
