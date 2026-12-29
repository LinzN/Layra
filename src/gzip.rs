//! Answers go out compressed: Layra often runs at home, where the upload is the slowest part of
//! the way to a phone on the road.

use axum::body::{to_bytes, Body, HttpBody};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use sha2::{Digest, Sha256};

/// Smaller answers fit into one or two packets anyway.
const MIN_SIZE: u64 = 2048;

/// The gzip file of `data`.
fn pack(data: &[u8], level: u8) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
    out.extend(miniz_oxide::deflate::compress_to_vec(data, level));
    out.extend(crate::zip::crc32(data).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}

fn accepted(headers: &HeaderMap) -> bool {
    let all = headers.get_all(header::ACCEPT_ENCODING).iter().filter_map(|h| h.to_str().ok());
    all.flat_map(|h| h.split(',')).any(|e| {
        let (name, q) = e.split_once(';').unwrap_or((e, ""));
        name.trim().eq_ignore_ascii_case("gzip") && !matches!(q.trim().trim_start_matches("q="), "0" | "0.0" | "0.00" | "0.000")
    })
}

/// Text; pictures, fonts and PDFs are compressed already.
fn worth_it(headers: &HeaderMap) -> bool {
    let kind = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    !headers.contains_key(header::CONTENT_ENCODING) && (kind.starts_with("application/json") || kind.starts_with("text/"))
}

/// Compresses the longer answers for whoever understands that.
pub async fn answers(req: Request, next: Next) -> Response {
    let wanted = accepted(req.headers());
    let res = next.run(req).await;
    if !wanted || !worth_it(res.headers()) || res.body().size_hint().exact().is_none_or(|n| n < MIN_SIZE) {
        return res;
    }
    let (mut head, body) = res.into_parts();
    let Ok(data) = to_bytes(body, usize::MAX).await else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let plain = data.clone();
    let body = match tokio::task::spawn_blocking(move || pack(&plain, 3)).await {
        Ok(packed) => {
            head.headers.remove(header::CONTENT_LENGTH);
            head.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            head.headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
            Body::from(packed)
        }
        Err(_) => Body::from(data),
    };
    Response::from_parts(head, body)
}

/// A page that is part of the program. The browser keeps it and only asks whether it is still
/// the same.
pub struct Page {
    plain: Bytes,
    packed: Bytes,
    /// Weak, because it stands for the page with and without compression.
    tag: String,
}

impl Page {
    pub fn new(html: &'static str) -> Self {
        let tag: String = Sha256::digest(html).iter().take(12).map(|b| format!("{b:02x}")).collect();
        Self { plain: Bytes::from_static(html.as_bytes()), packed: pack(html.as_bytes(), 9).into(), tag: format!("W/\"{tag}\"") }
    }

    pub fn answer(&self, headers: &HeaderMap) -> Response {
        let known = headers.get_all(header::IF_NONE_MATCH).iter().filter_map(|h| h.to_str().ok());
        // a proxy may have made something else of the rest of the tag
        let same = known.flat_map(|h| h.split(',')).any(|t| t.contains(self.tag.trim_start_matches("W/").trim_matches('"')));
        let gzip = accepted(headers);
        let mut res = if same {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            Body::from(if gzip { self.packed.clone() } else { self.plain.clone() }).into_response()
        };
        let mut set = |name, value: &str| res.headers_mut().insert(name, HeaderValue::from_str(value).expect("ASCII"));
        set(header::ETAG, &self.tag);
        set(header::CACHE_CONTROL, "private, no-cache");
        set(header::VARY, "accept-encoding");
        if !same {
            set(header::CONTENT_TYPE, "text/html; charset=utf-8");
            if gzip {
                set(header::CONTENT_ENCODING, "gzip");
            }
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::{middleware, Router};

    fn unpack(data: &[u8]) -> Vec<u8> {
        assert_eq!(data[..3], [0x1f, 0x8b, 8]);
        let out = miniz_oxide::inflate::decompress_to_vec(&data[10..data.len() - 8]).unwrap();
        assert_eq!(data[data.len() - 8..data.len() - 4], crate::zip::crc32(&out).to_le_bytes());
        assert_eq!(data[data.len() - 4..], (out.len() as u32).to_le_bytes());
        out
    }

    #[tokio::test]
    async fn long_text_is_compressed() {
        let page: &'static str = Box::leak("<p>Größe</p>".repeat(900).into_boxed_str());
        let index = std::sync::Arc::new(Page::new(page));
        let json = |n: usize| get(move || async move { axum::Json(vec!["Halter"; n]) });
        let app = Router::new()
            .route("/", get(move |h: HeaderMap| async move { index.answer(&h) }))
            .route("/long", json(1000))
            .route("/short", json(3))
            .route("/pdf", get(|| async { ([(header::CONTENT_TYPE, "application/pdf")], vec![0u8; 9000]) }))
            .layer(middleware::from_fn(answers));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let ask = |path: &str, headers: &[(&str, &str)]| {
            let mut r = client.get(format!("{url}{path}"));
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            async move {
                let r = r.send().await.unwrap();
                let of = |k: &str| r.headers().get(k).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
                let head = (r.status().as_u16(), of("content-encoding"), of("etag"), of("content-length"));
                (head, r.bytes().await.unwrap())
            }
        };
        let gzip = ("accept-encoding", "br, gzip;q=0.8");

        let want = serde_json::to_vec(&vec!["Halter"; 1000]).unwrap();
        let ((status, how, _, size), body) = ask("/long", &[gzip]).await;
        assert_eq!((status, how.as_str(), size), (200, "gzip", body.len().to_string()));
        assert!(unpack(&body) == want && body.len() < want.len() / 10);
        for accept in ["", "br", "gzip;q=0"] {
            let ((_, how, ..), body) = ask("/long", &[("accept-encoding", accept)]).await;
            assert!(how.is_empty() && body == want, "{accept}");
        }
        for path in ["/short", "/pdf"] {
            assert_eq!(ask(path, &[gzip]).await.0 .1, "", "{path}");
        }

        let ((status, how, tag, _), body) = ask("/", &[gzip]).await;
        assert!((status, how.as_str()) == (200, "gzip") && unpack(&body) == page.as_bytes() && tag.starts_with("W/\""));
        let ((_, how, same, _), body) = ask("/", &[]).await;
        assert!(how.is_empty() && same == tag && body == page.as_bytes());
        // Apache adds "-gzip" to the tag of what it compresses itself
        for known in [tag.clone(), format!("{}-gzip\"", tag.trim_end_matches('"'))] {
            let ((status, ..), body) = ask("/", &[gzip, ("if-none-match", &known)]).await;
            assert!(status == 304 && body.is_empty(), "{known}");
        }
        assert_eq!(ask("/", &[("if-none-match", "W/\"0123\"")]).await.0 .0, 200);
    }
}
