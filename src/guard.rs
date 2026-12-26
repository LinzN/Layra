//! Protection of the web interface: who is calling (also behind a reverse proxy), requests that
//! other websites make with the user's login, and headers that tell the browser what a page may do.

use axum::extract::{ConnectInfo, Request};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::LazyLock;

fn text<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").trim()
}

/// Address in the own network: loopback, private, link-local, or a VPN like Tailscale.
pub fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local() || (a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64),
        IpAddr::V6(a) => a.is_loopback() || a.segments()[0] & 0xfe00 == 0xfc00 || a.segments()[0] & 0xffc0 == 0xfe80,
    }
}

fn parse_ip(s: &str) -> Option<IpAddr> {
    let s = s.trim();
    s.parse::<IpAddr>().ok().or_else(|| s.parse::<SocketAddr>().ok().map(|a| a.ip())).map(|a| a.to_canonical())
}

/// Address of the visitor. A reverse proxy adds it at the end of X-Forwarded-For; everything
/// further left comes from the visitor and may be made up. So it is the last address that is no
/// proxy: proxies are the addresses of the own network and `trusted` (`web.trustedProxies`).
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpAddr]) -> IpAddr {
    let mut ip = peer.to_canonical();
    let list: Vec<&str> = headers.get_all("x-forwarded-for").iter().filter_map(|h| h.to_str().ok()).flat_map(|h| h.split(',')).collect();
    for next in list.into_iter().rev() {
        if !private(ip) && !trusted.contains(&ip) {
            break;
        }
        let Some(next) = parse_ip(next) else { break };
        ip = next;
    }
    ip
}

/// `client_ip` of a request.
pub fn client(req: &Request, trusted: &[IpAddr]) -> IpAddr {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip()).unwrap_or(Ipv4Addr::LOCALHOST.into());
    client_ip(peer, req.headers(), trusted)
}

/// `web.trustedProxies` of the config file.
pub fn proxies(list: &[String]) -> Vec<IpAddr> {
    list.iter()
        .filter(|s| !s.trim().is_empty())
        .filter_map(|s| {
            let ip = parse_ip(s);
            if ip.is_none() {
                tracing::warn!("web.trustedProxies: {s} ist keine IP-Adresse");
            }
            ip
        })
        .collect()
}

/// Is the page open under https (usually a proxy in front does that)? Not every proxy says so,
/// but with a login the browser names the address of the page.
pub fn https(headers: &HeaderMap) -> bool {
    let proto = text(headers, "x-forwarded-proto").split(',').next().unwrap_or("");
    proto.trim().eq_ignore_ascii_case("https") || text(headers, "origin").starts_with("https://")
}

/// Does a writing request come from Layra's own pages (or from no browser at all)? The browser
/// also sends the session cookie when a page of another subdomain calls Layra.
pub fn same_origin(headers: &HeaderMap) -> bool {
    match text(headers, "sec-fetch-site") {
        "" => {}
        site => return site == "same-origin" || site == "none",
    }
    // browsers leave it out under plain http, as in the own network
    let origin = text(headers, "origin");
    let Some((_, host)) = origin.split_once("://") else { return origin.is_empty() };
    let is_host = |name: &str| text(headers, name).split(',').any(|h| h.trim().eq_ignore_ascii_case(host));
    is_host("host") || is_host("x-forwarded-host")
}

/// Pages may only run their own script, known by its hash: text from customers, marketplaces or
/// printers never becomes code, even if it should get into a page unescaped.
static PAGE_POLICY: LazyLock<HeaderValue> = LazyLock::new(|| {
    let hashes: String = [crate::web::INDEX_HTML, crate::web::LOGIN_HTML].iter().flat_map(|p| script_hashes(p)).collect();
    HeaderValue::from_str(&format!(
        "default-src 'self'; script-src 'self'{hashes}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; frame-src 'self' blob:; \
         object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'"
    ))
    .expect("ASCII")
});

fn script_hashes(page: &str) -> Vec<String> {
    // browsers read line ends as \n (a checkout on Windows has \r\n)
    let page = page.replace("\r\n", "\n");
    let scripts = page.split("<script>").skip(1).filter_map(|s| s.split("</script>").next());
    scripts.map(|s| format!(" 'sha256-{}'", base64::engine::general_purpose::STANDARD.encode(Sha256::digest(s)))).collect()
}

/// Headers for every answer.
pub async fn headers(req: Request, next: Next) -> Response {
    let page = !req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let kind = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let policy = if page {
        PAGE_POLICY.clone()
    } else if kind == "application/pdf" {
        // the PDF viewer of the browser needs its own scripts
        HeaderValue::from_static("frame-ancestors 'self'")
    } else {
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'self'")
    };
    let mut set = |name: HeaderName, value: HeaderValue| {
        res.headers_mut().entry(name).or_insert(value);
    };
    set(header::CONTENT_SECURITY_POLICY, policy);
    set(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    set(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    set(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    set(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex"));
    if kind.starts_with("application/json") {
        set(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(list: &[(&'static str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in list {
            m.append(*k, v.parse().unwrap());
        }
        m
    }

    #[test]
    fn visitor_behind_proxies() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let of = |peer: &str, xff: &[&str], trusted: &[IpAddr]| {
            client_ip(ip(peer), &map(&xff.iter().map(|x| ("x-forwarded-for", *x)).collect::<Vec<_>>()), trusted).to_string()
        };
        assert_eq!(of("10.0.0.2", &["203.0.113.9"], &[]), "203.0.113.9");
        assert_eq!(of("::ffff:10.0.0.2", &["203.0.113.9:4711"], &[]), "203.0.113.9");
        // made up by the visitor, the proxy appends the real address (in the same or a new header)
        assert_eq!(of("127.0.0.1", &["10.0.0.7, 1.1.1.1, 203.0.113.9"], &[]), "203.0.113.9");
        assert_eq!(of("127.0.0.1", &["1.1.1.1", "203.0.113.9"], &[]), "203.0.113.9");
        // two proxies in the own network, visitor in the own network, no proxy
        assert_eq!(of("127.0.0.1", &["203.0.113.9, 192.168.1.3"], &[]), "203.0.113.9");
        assert_eq!(of("127.0.0.1", &["192.168.1.50"], &[]), "192.168.1.50");
        assert_eq!(of("10.0.0.2", &[], &[]), "10.0.0.2");
        // directly from outside the header counts for nothing, unless the address is a known proxy
        assert_eq!(of("198.51.100.4", &["1.1.1.1"], &[]), "198.51.100.4");
        assert_eq!(of("198.51.100.4", &["1.1.1.1"], &proxies(&["198.51.100.4".into(), "x".into()])), "1.1.1.1");
        assert_eq!(of("fd00::1", &["2001:db8::5"], &[]), "2001:db8::5");
        assert_eq!(of("127.0.0.1", &["unknown"], &[]), "127.0.0.1");
    }

    #[test]
    fn requests_of_other_sites() {
        assert!(same_origin(&map(&[])), "no browser");
        assert!(same_origin(&map(&[("sec-fetch-site", "same-origin"), ("origin", "https://layra.example"), ("host", "10.0.0.2:8090")])));
        assert!(!same_origin(&map(&[("sec-fetch-site", "same-site"), ("origin", "https://shop.example")])));
        assert!(!same_origin(&map(&[("sec-fetch-site", "cross-site")])));
        assert!(same_origin(&map(&[("origin", "http://10.0.0.2:8090"), ("host", "10.0.0.2:8090")])));
        assert!(same_origin(&map(&[("origin", "http://Layra.local"), ("host", "10.0.0.2:8090"), ("x-forwarded-host", "layra.local")])));
        assert!(!same_origin(&map(&[("origin", "http://10.0.0.3"), ("host", "10.0.0.2:8090")])));
        assert!(!same_origin(&map(&[("origin", "null"), ("host", "10.0.0.2:8090")])));
    }

    #[test]
    fn https_and_script_hashes() {
        assert!(https(&map(&[("x-forwarded-proto", "https")])) && https(&map(&[("origin", "https://layra.example")])));
        assert!(!https(&map(&[("origin", "http://10.0.0.2:8090")])) && !https(&map(&[])));
        // echo -n 'alert(1)' | openssl dgst -sha256 -binary | base64
        assert_eq!(script_hashes("<script>alert(1)</script>"), [" 'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='"]);
        assert_eq!(script_hashes("<script>\r\na\r\n</script>"), script_hashes("<script>\na\n</script>"));
        for page in [crate::web::INDEX_HTML, crate::web::LOGIN_HTML] {
            assert_eq!(script_hashes(page).len(), 1);
            let page = page.to_lowercase();
            for handler in ["onclick=", "onerror=", "onload=", "onchange=", "onsubmit=", "javascript:"] {
                assert!(!page.contains(&format!("{handler}\"")), "{handler} is blocked by the policy, use addEventListener");
            }
        }
    }
}
