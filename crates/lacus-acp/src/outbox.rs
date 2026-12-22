//! Account reliable application output until the transport flushes each frame.
use agent_client_protocol::{
    Client, ConnectionTo, Error, RequestCancellation, Responder, UntypedMessage,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

/// Frames the transport already flushed before their caller reserved them
/// (the request enqueue/flush race); bounded so stray unknown lines cannot
/// grow memory without limit.
const EARLY_FLUSHED_LIMIT: usize = 256;

#[derive(Default)]
struct Pending {
    bytes: usize,
    frames: HashMap<String, VecDeque<usize>>,
    early_flushed: VecDeque<String>,
}
#[derive(Clone, Default)]
pub(crate) struct Outbox {
    pending: Arc<Mutex<Pending>>,
    failed: CancellationToken,
    flushed: Arc<tokio::sync::Notify>,
}
fn overflow() -> Error {
    Error::new(-32001, "ACP reliable output exceeds its 16 MiB budget")
}
fn key(value: &Value) -> String {
    if let Some(id) = value.get("id") {
        format!(
            "{}:{id}",
            if value.get("method").is_some() {
                "request"
            } else {
                "response"
            }
        )
    } else {
        format!("notification:{}", value["method"])
    }
}
impl Outbox {
    /// Accounts for a frame until `flushed` sees it. Returns whether bytes
    /// were added; `false` means the transport had already flushed that key
    /// before this caller reserved it.
    fn reserve(&self, value: &Value) -> Result<bool, Error> {
        let size = serde_json::to_vec(value)
            .map_err(|_| Error::internal_error())?
            .len()
            + 1;
        let frame_key = key(value);
        let mut pending = self.pending.lock().unwrap();
        if self.failed.is_cancelled() {
            pending.early_flushed.clear();
            return Err(overflow());
        }
        if frame_key.starts_with("request:")
            && let Some(index) = pending
                .early_flushed
                .iter()
                .position(|known| known == &frame_key)
        {
            pending.early_flushed.remove(index);
            return Ok(false);
        }
        if pending.bytes + size > super::FRAME_LIMIT {
            self.failed.cancel();
            pending.early_flushed.clear();
            return Err(overflow());
        }
        pending.bytes += size;
        pending.frames.entry(frame_key).or_default().push_back(size);
        Ok(true)
    }
    /// Drops the most recently reserved frame sharing `value`'s key after a
    /// failed send, waking waiters when the outbox becomes empty.
    fn rollback(&self, value: &Value) {
        let frame_key = key(value);
        let mut pending = self.pending.lock().unwrap();
        if let Some(queue) = pending.frames.get_mut(&frame_key)
            && let Some(size) = queue.pop_back()
        {
            if queue.is_empty() {
                pending.frames.remove(&frame_key);
            }
            pending.bytes -= size;
            if pending.bytes == 0 {
                self.flushed.notify_waiters();
            }
        }
    }
    pub(crate) async fn failed(&self) {
        self.failed.cancelled().await;
    }
    pub(crate) async fn drained(&self) -> Result<(), Error> {
        loop {
            let notified = self.flushed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.pending.lock().unwrap().bytes == 0 {
                return Ok(());
            }
            tokio::select! {
                () = notified.as_mut() => {}
                () = self.failed.cancelled() => return Err(overflow()),
            }
        }
    }
    pub(crate) fn error(&self) -> Error {
        overflow()
    }
    pub(crate) fn flushed(&self, line: &str) {
        // Lines is the SDK's serialized transport boundary, including SDK-owned errors.
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let key = key(&value);
        let mut pending = self.pending.lock().unwrap();
        if let Some(queue) = pending.frames.get_mut(&key)
            && let Some(size) = queue.pop_front()
        {
            if queue.is_empty() {
                pending.frames.remove(&key);
            }
            pending.bytes -= size;
            if pending.bytes == 0 {
                self.flushed.notify_waiters();
            }
        } else if key.starts_with("request:")
            && !pending.early_flushed.iter().any(|known| known == &key)
        {
            if pending.early_flushed.len() >= EARLY_FLUSHED_LIMIT {
                pending.early_flushed.pop_front();
            }
            pending.early_flushed.push_back(key);
        }
    }
    pub(crate) fn notify(
        &self,
        cx: &ConnectionTo<Client>,
        method: &str,
        params: Value,
    ) -> Result<(), Error> {
        let frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        let reserved = self.reserve(&frame)?;
        let message = match UntypedMessage::new(method, params) {
            Ok(message) => message,
            Err(error) => {
                if reserved {
                    self.rollback(&frame);
                }
                return Err(error);
            }
        };
        if let Err(error) = cx.send_notification(message) {
            if reserved {
                self.rollback(&frame);
            }
            return Err(error);
        }
        Ok(())
    }
    pub(crate) async fn request(
        &self,
        cx: &ConnectionTo<Client>,
        method: &str,
        params: Value,
    ) -> Result<Value, Error> {
        let request = cx.send_request(UntypedMessage::new(method, params.clone())?);
        self.reserve(&json!({"jsonrpc":"2.0","id":request.id(),"method":method,"params":params}))?;
        request.block_task().await
    }
}

pub(crate) struct Reply {
    responder: Arc<Mutex<Option<Responder>>>,
    outbox: Outbox,
    cancellation: RequestCancellation,
    done: CancellationToken,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Reply {
    pub(crate) fn new(
        responder: Responder,
        outbox: Outbox,
        tasks: &tokio_util::task::TaskTracker,
        stop: CancellationToken,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Self {
        let read = permit.is_some()
            && matches!(
                responder.method(),
                "session/list" | "session/load" | "session/resume" | "_lody/session/history/read"
            );
        let cancellation = responder.cancellation();
        let responder = Arc::new(Mutex::new(Some(responder)));
        let done = CancellationToken::new();
        if read {
            let responder = responder.clone();
            let outbox = outbox.clone();
            let cancellation = cancellation.clone();
            let done = done.clone();
            tasks.spawn(async move {
                tokio::select! {
                    () = stop.cancelled()=>{},
                    () = done.cancelled()=>{},
                    () = cancellation.cancelled()=>{
                        if let Some(responder) = responder.lock().unwrap().take() { let _ = send(responder,Err(Error::request_cancelled()),&outbox); }
                    }
                }
            });
        }
        Self {
            responder,
            outbox,
            cancellation,
            done,
            _permit: permit,
        }
    }
    pub(crate) fn cancellation(&self) -> RequestCancellation {
        self.cancellation.clone()
    }
    pub(crate) fn respond(self, value: Value) -> Result<(), Error> {
        self.respond_with_result(Ok(value))
    }
    pub(crate) fn respond_with_error(self, error: Error) -> Result<(), Error> {
        self.respond_with_result(Err(error))
    }
    pub(crate) fn respond_with_result(self, result: Result<Value, Error>) -> Result<(), Error> {
        let Some(responder) = self.responder.lock().unwrap().take() else {
            return Ok(());
        };
        send(responder, result, &self.outbox)
    }
}
impl Drop for Reply {
    fn drop(&mut self) {
        self.done.cancel();
    }
}
fn send(responder: Responder, result: Result<Value, Error>, outbox: &Outbox) -> Result<(), Error> {
    let frame = match &result {
        Ok(value) => json!({"jsonrpc":"2.0","id":responder.id(),"result":value}),
        Err(error) => json!({"jsonrpc":"2.0","id":responder.id(),"error":error}),
    };
    let reserved = outbox.reserve(&frame)?;
    if let Err(error) = responder.respond_with_result(result) {
        if reserved {
            outbox.rollback(&frame);
        }
        return Err(error);
    }
    Ok(())
}
