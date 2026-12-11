//! A thin client for the Chrome DevTools Protocol over the debugging pipe: JSON messages
//! ending in a zero byte, requests matched to answers by id, events tagged with the session
//! they belong to (flat sessions: one connection for the browser and every tab).
//!
//! The pipe is read and written on two threads of their own, so a tool waiting for an
//! answer never holds up the events, and the other way round.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// Said when the browser is gone: it closed, crashed or was closed by prowl.
pub const CLOSED: &str = "the browser closed";
/// Most commands answer at once; one that does not within this long never will.
const TIMEOUT: Duration = Duration::from_secs(30);

/// An event: which session sent it (None: the browser), its method and parameters.
#[derive(Debug)]
pub struct Event {
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type Pending = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

/// The connection; cheap to clone, usable from any task.
#[derive(Clone)]
pub struct Cdp {
    inner: Arc<Inner>,
}

struct Inner {
    write: std::sync::mpsc::Sender<Vec<u8>>,
    /// None once the pipe closed: nothing can be answered any more.
    pending: Mutex<Option<Pending>>,
    next: AtomicU64,
}

impl Cdp {
    /// Starts the reader and writer threads; events arrive on the receiver, which ends when
    /// the browser closes the pipe.
    pub fn start(
        read: impl Read + Send + 'static,
        write: impl Write + Send + 'static,
    ) -> (Cdp, mpsc::UnboundedReceiver<Event>) {
        let (to_pipe, from_cdp) = std::sync::mpsc::channel::<Vec<u8>>();
        let inner = Arc::new(Inner {
            write: to_pipe,
            pending: Mutex::new(Some(HashMap::new())),
            next: AtomicU64::new(0),
        });
        std::thread::spawn(move || {
            let mut write = write;
            for mut message in from_cdp {
                message.push(0);
                if write
                    .write_all(&message)
                    .and_then(|()| write.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        let (events, received) = mpsc::unbounded_channel();
        let reader = inner.clone();
        std::thread::spawn(move || {
            let mut read = BufReader::with_capacity(1 << 16, read);
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                match read.read_until(0, &mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if buffer.last() == Some(&0) {
                    buffer.pop();
                }
                let Ok(mut message) = serde_json::from_slice::<Value>(&buffer) else {
                    continue;
                };
                if let Some(id) = message.get("id").and_then(Value::as_u64) {
                    let answer = match message.get("error") {
                        Some(error) => Err(error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("the browser refused the command")
                            .to_string()),
                        None => Ok(message
                            .get_mut("result")
                            .map(Value::take)
                            .unwrap_or(Value::Null)),
                    };
                    let waiting = reader
                        .pending
                        .lock()
                        .unwrap()
                        .as_mut()
                        .and_then(|p| p.remove(&id));
                    if let Some(waiting) = waiting {
                        let _ = waiting.send(answer);
                    }
                    continue;
                }
                let Some(method) = message.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let event = Event {
                    session: message
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(String::from),
                    method: method.to_string(),
                    params: message
                        .get_mut("params")
                        .map(Value::take)
                        .unwrap_or(Value::Null),
                };
                if events.send(event).is_err() {
                    break;
                }
            }
            // Every request still waiting learns that no answer comes.
            if let Some(pending) = reader.pending.lock().unwrap().take() {
                for (_, waiting) in pending {
                    let _ = waiting.send(Err(CLOSED.into()));
                }
            }
        });
        (Cdp { inner }, received)
    }

    /// Sends a command now and returns its answer as a future, so several commands can go
    /// out before any answer is awaited. A session's commands run in the order sent.
    pub fn send(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, String>> + Send + 'static {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = oneshot::channel();
        let open = match self.inner.pending.lock().unwrap().as_mut() {
            Some(pending) => {
                pending.insert(id, answer);
                true
            }
            None => false,
        };
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let sent = open
            && self
                .inner
                .write
                .send(message.to_string().into_bytes())
                .is_ok();
        let inner = self.inner.clone();
        let method = method.to_string();
        async move {
            if !sent {
                return Err(CLOSED.to_string());
            }
            match tokio::time::timeout(TIMEOUT, answered).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_)) => Err(CLOSED.to_string()),
                Err(_) => {
                    if let Some(pending) = inner.pending.lock().unwrap().as_mut() {
                        pending.remove(&id);
                    }
                    Err(format!(
                        "the browser did not answer {method} within {} s",
                        TIMEOUT.as_secs()
                    ))
                }
            }
        }
    }

    /// Whether the pipe is still open.
    pub fn is_open(&self) -> bool {
        self.inner.pending.lock().unwrap().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A browser stand-in: answers command 1 with an error, command 2 with a result, sends
    /// an event in between, then closes the pipe while command 3 waits.
    #[tokio::test]
    async fn matches_answers_by_id_passes_events_and_fails_what_waits_when_closed() {
        let (ours, mut browser_writes) = std::io::pipe().unwrap();
        let (browser_reads, theirs) = std::io::pipe().unwrap();
        let (cdp, mut events) = Cdp::start(ours, theirs);
        let first = cdp.send(None, "A.one", json!({}));
        let second = cdp.send(Some("S1"), "A.two", json!({ "x": 1 }));
        let third = cdp.send(None, "A.three", json!({}));
        let mut sent = BufReader::new(browser_reads);
        let mut message = Vec::new();
        for _ in 0..3 {
            message.clear();
            sent.read_until(0, &mut message).unwrap();
        }
        assert_eq!(message.pop(), Some(0));
        let last: Value = serde_json::from_slice(&message).unwrap();
        assert_eq!(last, json!({ "id": 3, "method": "A.three", "params": {} }));
        let mut write = |text: &str| {
            browser_writes.write_all(text.as_bytes()).unwrap();
            browser_writes.write_all(&[0]).unwrap();
        };
        write(r#"{"method":"Page.loadEventFired","sessionId":"S1","params":{"t":1}}"#);
        write(r#"{"id":2,"result":{"ok":true}}"#);
        write(r#"{"id":1,"error":{"code":-32000,"message":"No such thing"}}"#);
        assert_eq!(first.await.unwrap_err(), "No such thing");
        assert_eq!(second.await.unwrap(), json!({ "ok": true }));
        let event = events.recv().await.unwrap();
        assert_eq!(
            (event.session.as_deref(), event.method.as_str()),
            (Some("S1"), "Page.loadEventFired")
        );
        drop(browser_writes);
        assert_eq!(third.await.unwrap_err(), CLOSED);
        assert!(events.recv().await.is_none());
        assert_eq!(
            cdp.send(None, "A.four", json!({})).await.unwrap_err(),
            CLOSED
        );
    }
}
