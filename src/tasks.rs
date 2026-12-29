//! Work in the background: a task that crashes is started again, and what has begun may finish
//! before Layra stops.

use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PAUSE: Duration = if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(10) };
const MAX_PAUSE: Duration = Duration::from_secs(900);

static BUSY: AtomicUsize = AtomicUsize::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

/// Work that must not be cut off halfway, like a listing that is on eBay but not saved yet.
pub struct Busy(());

impl Busy {
    fn new() -> Self {
        BUSY.fetch_add(1, Ordering::SeqCst);
        Busy(())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Marks one round of a background task. When Layra is about to stop, no new one begins.
pub async fn busy() -> Busy {
    let b = Busy::new();
    if STOPPING.load(Ordering::SeqCst) {
        drop(b);
        std::future::pending::<()>().await;
        unreachable!()
    }
    b
}

/// Layra is about to stop: waits for the work that has begun, but no longer than `at_most`.
pub async fn finish(at_most: Duration) {
    STOPPING.store(true, Ordering::SeqCst);
    let begun = Instant::now();
    while BUSY.load(Ordering::SeqCst) > 0 {
        if begun.elapsed() > at_most {
            tracing::warn!("Layra beendet sich, obwohl noch etwas läuft");
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Does something after the answer to a request, like sending a mail.
pub fn go(work: impl Future<Output = ()> + Send + 'static) {
    let busy = Busy::new();
    tokio::spawn(async move {
        let _busy = busy;
        work.await
    });
}

static RUNNING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Holds a piece of work that must not run twice at the same time.
pub struct Once(String);

impl Drop for Once {
    fn drop(&mut self) {
        RUNNING.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.0);
    }
}

/// None if this is under way already, as after a second click on "Senden".
pub fn once(what: String) -> Option<Once> {
    let new = RUNNING.lock().unwrap_or_else(|p| p.into_inner()).insert(what.clone());
    new.then(|| Once(what))
}

/// Starts a task that runs as long as Layra does. If it crashes, it is started again after a pause,
/// which gets longer when that happens again and again.
pub fn keep<F: Future<Output = ()> + Send + 'static>(name: &'static str, run: impl Fn() -> F + Send + 'static) {
    tokio::spawn(async move {
        let mut pause = PAUSE;
        loop {
            let begun = Instant::now();
            match tokio::spawn(run()).await {
                Err(e) if e.is_panic() => {}
                _ => return,
            }
            if begun.elapsed() > Duration::from_secs(3600) {
                pause = PAUSE;
            }
            tracing::error!("{name}: abgestürzt, neuer Start in {} s", pause.as_secs());
            crate::status::crashed(name);
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(MAX_PAUSE);
        }
    });
}

struct StopOnDrop(tokio::task::AbortHandle);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs a request in a task of its own. A change goes on when the browser leaves in the middle of
/// it: an article that is on eBay by now has to be saved here, too. A crash becomes an answer.
pub async fn detach(req: Request, next: Next) -> Response {
    let reading = matches!(*req.method(), Method::GET | Method::HEAD) && !req.uri().path().ends_with("/callback");
    let what = format!("{} {}", req.method(), req.uri().path());
    let busy = (!reading).then(Busy::new);
    let task = tokio::spawn(async move {
        let _busy = busy;
        next.run(req).await
    });
    let _reader = reading.then(|| StopOnDrop(task.abort_handle()));
    task.await.unwrap_or_else(|_| {
        tracing::error!("{what}: abgestürzt");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Da ist in Layra etwas schiefgegangen. Einzelheiten stehen im Protokoll des Servers." }))).into_response()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn a_crashed_task_starts_again() {
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        keep("Test", move || {
            let n = r.fetch_add(1, Ordering::SeqCst);
            async move { assert!(n >= 2, "crashes twice") }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3, "and is done after the third run");
    }

    #[test]
    fn a_second_click_does_nothing() {
        let first = once("Angebot 7".into());
        assert!(first.is_some() && once("Angebot 7".into()).is_none() && once("Angebot 8".into()).is_some());
        drop(first);
        assert!(once("Angebot 7".into()).is_some());
    }

    #[tokio::test]
    async fn a_change_goes_on_without_the_browser() {
        let done = Arc::new(AtomicUsize::new(0));
        let slow = |d: Arc<AtomicUsize>| {
            move || async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                d.fetch_add(1, Ordering::SeqCst);
            }
        };
        let app = axum::Router::new()
            .route("/slow", post(slow(done.clone())).get(slow(done.clone())))
            .route("/crash", get(|| async { if BUSY.load(Ordering::SeqCst) < usize::MAX { panic!("crash") } }))
            .layer(axum::middleware::from_fn(detach));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let leave = |method: &'static str| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(format!("{method} /slow HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        leave("GET").await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(done.load(Ordering::SeqCst), 0, "nobody reads the answer any more");
        leave("POST").await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(done.load(Ordering::SeqCst), 1, "the change is complete");

        let r = reqwest::get(format!("http://{addr}/crash")).await.unwrap();
        assert_eq!(r.status(), 500);
        assert!(r.text().await.unwrap().contains("schiefgegangen"));
    }
}
