use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message as AxumWsMessage, WebSocket};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures::{SinkExt, Stream, StreamExt};
use kivio_link_proto::{
    StreamWindow, TunnelFrame, WsTunnelFrameKind, DEFAULT_INITIAL_STREAM_WINDOW,
    TUNNEL_IDLE_PING_INTERVAL_SECS, TUNNEL_PROTOCOL_VERSION,
};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, VecDeque};
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use uuid::Uuid;

use crate::capacity::{Account, Busy, Capacity, Reservation};
use crate::crypto::now_epoch_ms;
use crate::db::{LinkDatabase, VerifiedEnvironmentCredential};
use crate::error::ApiError;

// Legacy hosts ignore response window updates. Allow one full host outbound
// queue (256 x 64 KiB) per reader, then reset only the stalled stream.
// A frame cap also bounds tiny events. Keep a final slot for disconnect/reset.
const MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;
const MAX_QUEUED_EVENTS: usize = 1024;
const IDLE_INTERVALS: usize = 3;
const IDLE_TIMEOUT: Duration =
    Duration::from_secs(TUNNEL_IDLE_PING_INTERVAL_SECS * IDLE_INTERVALS as u64);

// Queue entries own their reservations. Dropping a session, removing a
// stream before its reader drains, and cancelling a blocked send are all safe.
struct Queued<T> {
    item: T,
    _bytes: Option<Reservation>,
}

impl<T> Queued<T> {
    // Fixed-size relay control messages use the bounded channel's reserved slots.
    fn control(item: T) -> Self {
        Self { item, _bytes: None }
    }

    fn data(item: T, bytes: usize, account: &Account) -> Result<Self, Busy> {
        let size = bytes.saturating_add(std::mem::size_of::<Self>());
        Ok(Self {
            item,
            _bytes: Some(account.enqueue(size)?),
        })
    }
}

fn header_bytes(headers: &[(String, String)]) -> usize {
    headers
        .iter()
        .map(|(key, value)| key.len() + value.len() + std::mem::size_of::<(String, String)>())
        .sum()
}

#[derive(Debug)]
pub enum InboundStreamEvent {
    HttpResponseStart {
        status: u16,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    HttpResponseBody {
        data: Vec<u8>,
        end_stream: bool,
    },
    WsOpenAck {
        status: u16,
        selected_subprotocol: Option<String>,
        headers: Vec<(String, String)>,
    },
    WsFrame {
        frame_kind: WsTunnelFrameKind,
        data: Vec<u8>,
    },
    WsClose {
        code: Option<u16>,
        reason: Option<String>,
    },
    Reset {
        reason: String,
    },
    Overloaded,
    TunnelClosed,
}

impl InboundStreamEvent {
    fn queued_bytes(&self) -> usize {
        match self {
            Self::HttpResponseBody { data, .. } | Self::WsFrame { data, .. } => data.len(),
            Self::HttpResponseStart { headers, .. } => header_bytes(headers),
            Self::WsOpenAck {
                headers,
                selected_subprotocol,
                ..
            } => header_bytes(headers) + selected_subprotocol.as_ref().map_or(0, String::len),
            Self::WsClose { reason, .. } => reason.as_ref().map_or(0, String::len),
            Self::Reset { reason } => reason.len(),
            _ => 0,
        }
    }
}

#[derive(Debug)]
struct StreamFlowState {
    queued_bytes: AtomicUsize,
    window: Mutex<StreamWindow>,
    notify: Notify,
    closed: AtomicBool,
}

impl StreamFlowState {
    fn new(initial_window: u32) -> Self {
        Self {
            queued_bytes: AtomicUsize::new(0),
            window: Mutex::new(StreamWindow::new(initial_window)),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
        }
    }

    fn credit_send(&self, delta: u32) -> bool {
        let mut window = self.window.lock();
        if delta == 0 || delta > DEFAULT_INITIAL_STREAM_WINDOW - window.send_available() {
            return false;
        }
        if window.credit_send_window(delta).is_err() {
            return false;
        }
        drop(window);
        self.notify.notify_waiters();
        true
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn record_consumed(&self, bytes: usize) -> Option<u32> {
        self.window.lock().record_consumed(bytes)
    }
}

struct RegisteredStream {
    inbound_tx: mpsc::Sender<Queued<InboundStreamEvent>>,
    flow: Arc<StreamFlowState>,
}

pub struct TunnelSession {
    pub environment_id: String,
    pub user_id: String,
    pub generation: i64,
    account: Account,
    tunnel_slot: Arc<Reservation>,
    // Serialize health reads for this authenticated generation only.
    pub(crate) last_health: tokio::sync::Mutex<Option<Instant>>,
    last_inbound_ms: AtomicI64,
    outbound_tx: mpsc::Sender<Queued<TunnelFrame>>,
    shutdown_tx: mpsc::Sender<()>,
    next_stream_id: AtomicU32,
    streams: Mutex<HashMap<u32, RegisteredStream>>,
    closed: AtomicBool,
}

impl std::fmt::Debug for TunnelSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TunnelSession")
            .field("environment_id", &self.environment_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

pub struct ActiveTunnelStream {
    pub stream_id: u32,
    session: Arc<TunnelSession>,
    inbound_rx: mpsc::Receiver<Queued<InboundStreamEvent>>,
    pending_credit: Option<Pin<Box<dyn Future<Output = InboundStreamEvent> + Send + Sync>>>,
    flow: Arc<StreamFlowState>,
    finished_cleanly: bool,
    _stream_slot: Reservation,
    delivering: Option<Reservation>,
}

impl Drop for ActiveTunnelStream {
    fn drop(&mut self) {
        if self.session.remove_stream(self.stream_id)
            && !self.finished_cleanly
            && !self.session.is_closed()
        {
            let _ = self
                .session
                .outbound_tx
                .try_send(Queued::control(TunnelFrame::StreamReset {
                    stream_id: self.stream_id,
                    reason: "stream_dropped".to_string(),
                }));
        }
    }
}

impl ActiveTunnelStream {
    pub fn poll_recv_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<InboundStreamEvent>> {
        if let Some(pending) = &mut self.pending_credit {
            let evt = ready!(pending.as_mut().poll(cx));
            self.pending_credit = None;
            return Poll::Ready(Some(evt));
        }
        // Retain the charge while the client socket is writing, including
        // cancelled select polls and a blocked return-window update.
        self.delivering = None;
        let Some(entry) = ready!(self.inbound_rx.poll_recv(cx)) else {
            return Poll::Ready(None);
        };
        let evt = entry.item;
        let bytes = evt.queued_bytes();
        self.delivering = entry._bytes;
        if self.delivering.is_some() {
            self.flow.queued_bytes.fetch_sub(bytes, Ordering::Relaxed);
        }
        match &evt {
            InboundStreamEvent::HttpResponseStart {
                end_stream: true, ..
            }
            | InboundStreamEvent::HttpResponseBody {
                end_stream: true, ..
            }
            | InboundStreamEvent::WsClose { .. }
            | InboundStreamEvent::Reset { .. }
            | InboundStreamEvent::Overloaded
            | InboundStreamEvent::TunnelClosed => self.finished_cleanly = true,
            InboundStreamEvent::HttpResponseBody { .. } | InboundStreamEvent::WsFrame { .. }
                if bytes > 0 && !self.flow.closed.load(Ordering::SeqCst) =>
            {
                if let Some(delta_bytes) = self.flow.record_consumed(bytes) {
                    let update = TunnelFrame::StreamWindowUpdate {
                        stream_id: self.stream_id,
                        delta_bytes,
                    };
                    let tx = &self.session.outbound_tx;
                    match tx.try_send(Queued::control(update)) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            return Poll::Ready(Some(InboundStreamEvent::TunnelClosed))
                        }
                        Err(mpsc::error::TrySendError::Full(update)) => {
                            // A lost credit can stall the host forever. Keep both the event and
                            // its send future on this stream across cancelled select! polls.
                            let tx = tx.clone();
                            self.pending_credit = Some(Box::pin(async move {
                                if tx.send(update).await.is_ok() {
                                    evt
                                } else {
                                    InboundStreamEvent::TunnelClosed
                                }
                            }));
                            return self.poll_recv_event(cx);
                        }
                    }
                }
            }
            _ => {}
        }
        Poll::Ready(Some(evt))
    }

    pub async fn recv(&mut self) -> Option<InboundStreamEvent> {
        poll_fn(|cx| self.poll_recv_event(cx)).await
    }

    pub async fn send_http_request_body_chunk(
        &self,
        mut data: &[u8],
        end_stream: bool,
    ) -> Result<(), TunnelDispatchError> {
        if data.is_empty() {
            return self
                .session
                .send_frame(TunnelFrame::HttpRequestBody {
                    stream_id: self.stream_id,
                    data: Vec::new(),
                    end_stream,
                })
                .await;
        }
        while !data.is_empty() {
            let budget = self
                .acquire_send_budget(data.len())
                .await
                .map_err(TunnelDispatchError::Protocol)?;
            let (chunk, rest) = data.split_at(budget);
            data = rest;
            let is_last = data.is_empty() && end_stream;
            self.session
                .send_frame(TunnelFrame::HttpRequestBody {
                    stream_id: self.stream_id,
                    data: chunk.to_vec(),
                    end_stream: is_last,
                })
                .await?;
        }
        Ok(())
    }

    pub async fn send_ws_frame(
        &self,
        frame_kind: WsTunnelFrameKind,
        data: Vec<u8>,
    ) -> Result<(), TunnelDispatchError> {
        // Unlike HTTP chunks, one WS message must be sent atomically. Its
        // own credit cannot arrive until the host has received it in full.
        if data.len() > DEFAULT_INITIAL_STREAM_WINDOW as usize {
            return Err(TunnelDispatchError::Protocol(
                "WebSocket message exceeds the tunnel stream window".to_string(),
            ));
        }
        if !data.is_empty() {
            let mut remaining = data.len();
            while remaining > 0 {
                let granted = self
                    .acquire_send_budget(remaining)
                    .await
                    .map_err(TunnelDispatchError::Protocol)?;
                remaining -= granted;
            }
        }
        self.session
            .send_frame(TunnelFrame::WsFrame {
                stream_id: self.stream_id,
                frame_kind,
                data,
            })
            .await
    }

    pub async fn send_ws_close(&mut self, code: Option<u16>, reason: Option<String>) {
        // The WebSocket close payload is bounded to 125 bytes by the transport.
        self.finished_cleanly = self
            .session
            .outbound_tx
            .send(Queued::control(TunnelFrame::WsClose {
                stream_id: self.stream_id,
                code,
                reason,
            }))
            .await
            .is_ok();
    }

    async fn acquire_send_budget(&self, wanted: usize) -> Result<usize, String> {
        loop {
            let notified = self.flow.notify.notified();
            if self.flow.closed.load(Ordering::SeqCst) || self.session.is_closed() {
                return Err("tunnel stream closed while awaiting flow-control window".to_string());
            }
            {
                let mut guard = self.flow.window.lock();
                let granted = guard.consume_send_budget(wanted);
                if granted > 0 {
                    return Ok(granted);
                }
            }
            tokio::time::timeout(Duration::from_secs(30), notified)
                .await
                .map_err(|_| "timed out waiting for tunnel stream window update".to_string())?;
        }
    }
}

impl TunnelSession {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn last_inbound_epoch_ms(&self) -> i64 {
        self.last_inbound_ms.load(Ordering::Acquire)
    }

    pub fn open_stream(self: &Arc<Self>) -> Result<ActiveTunnelStream, TunnelDispatchError> {
        self.register_stream(self.account.stream().map_err(TunnelDispatchError::Busy)?)
    }

    fn register_stream(
        self: &Arc<Self>,
        slot: Reservation,
    ) -> Result<ActiveTunnelStream, TunnelDispatchError> {
        let mut guard = self.streams.lock();
        if self.is_closed() {
            return Err(TunnelDispatchError::Offline);
        }
        let stream_id = loop {
            let id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 && !guard.contains_key(&id) {
                break id;
            }
        };
        let (inbound_tx, inbound_rx) = mpsc::channel(MAX_QUEUED_EVENTS + 1);
        let flow = Arc::new(StreamFlowState::new(DEFAULT_INITIAL_STREAM_WINDOW));
        guard.insert(
            stream_id,
            RegisteredStream {
                inbound_tx,
                flow: Arc::clone(&flow),
            },
        );
        drop(guard);

        Ok(ActiveTunnelStream {
            stream_id,
            session: Arc::clone(self),
            inbound_rx,
            pending_credit: None,
            flow,
            finished_cleanly: false,
            _stream_slot: slot,
            delivering: None,
        })
    }

    pub async fn send_frame(&self, frame: TunnelFrame) -> Result<(), TunnelDispatchError> {
        let bytes = match &frame {
            TunnelFrame::HttpRequestStart {
                headers,
                path_and_query,
                method,
                ..
            } => header_bytes(headers) + path_and_query.len() + method.len(),
            TunnelFrame::WsOpen {
                headers,
                path_and_query,
                subprotocols,
                ..
            } => {
                header_bytes(headers)
                    + path_and_query.len()
                    + subprotocols.iter().map(String::len).sum::<usize>()
            }
            _ => frame.payload_len(),
        };
        let entry = Queued::data(frame, bytes, &self.account).map_err(TunnelDispatchError::Busy)?;
        self.outbound_tx
            .send(entry)
            .await
            .map_err(|_| TunnelDispatchError::Offline)
    }

    fn remove_stream(&self, stream_id: u32) -> bool {
        if let Some(reg) = self.streams.lock().remove(&stream_id) {
            reg.flow.mark_closed();
            return true;
        }
        false
    }

    /// Only frames understood by the relay and addressed to a live stream
    /// count as activity. Application Ping/Pong freshness is checked by the socket.
    fn handle_inbound_frame(&self, frame: TunnelFrame) -> bool {
        let stream_id = frame.stream_id();
        let event = match frame {
            TunnelFrame::Ping { seq, sent_at_ms } => {
                let _ = self
                    .outbound_tx
                    .try_send(Queued::control(TunnelFrame::Pong {
                        seq,
                        sent_at_ms,
                        echoed_at_ms: now_epoch_ms(),
                    }));
                return true;
            }
            TunnelFrame::HttpResponseStart {
                status,
                headers,
                end_stream,
                ..
            } => InboundStreamEvent::HttpResponseStart {
                status,
                headers,
                end_stream,
            },
            TunnelFrame::HttpResponseBody {
                data, end_stream, ..
            } => InboundStreamEvent::HttpResponseBody { data, end_stream },
            TunnelFrame::WsOpenAck {
                status,
                selected_subprotocol,
                headers,
                ..
            } => InboundStreamEvent::WsOpenAck {
                status,
                selected_subprotocol,
                headers,
            },
            TunnelFrame::WsFrame {
                frame_kind, data, ..
            } => InboundStreamEvent::WsFrame { frame_kind, data },
            TunnelFrame::WsClose { code, reason, .. } => {
                InboundStreamEvent::WsClose { code, reason }
            }
            TunnelFrame::StreamReset { reason, .. } => InboundStreamEvent::Reset { reason },
            TunnelFrame::StreamWindowUpdate { delta_bytes, .. } => {
                return self
                    .streams
                    .lock()
                    .get(&stream_id)
                    .is_some_and(|reg| reg.flow.credit_send(delta_bytes));
            }
            TunnelFrame::Hello { .. }
            | TunnelFrame::Pong { .. }
            | TunnelFrame::HttpRequestStart { .. }
            | TunnelFrame::HttpRequestBody { .. }
            | TunnelFrame::WsOpen { .. } => return false,
        };
        let mut streams = self.streams.lock();
        let Some(reg) = streams.get(&stream_id) else {
            return false;
        };
        let terminal = matches!(
            event,
            InboundStreamEvent::WsClose { .. } | InboundStreamEvent::Reset { .. }
        );
        let size = event.queued_bytes();
        let room = (terminal || reg.inbound_tx.capacity() > 1)
            && reg
                .flow
                .queued_bytes
                .load(Ordering::Relaxed)
                .saturating_add(size)
                <= MAX_QUEUED_BYTES;
        let entry = room
            .then(|| Queued::data(event, size, &self.account).ok())
            .flatten();
        if let Some(entry) = entry {
            reg.flow.queued_bytes.fetch_add(size, Ordering::Relaxed);
            let _ = reg.inbound_tx.try_send(entry);
            if terminal {
                reg.flow.mark_closed();
                streams.remove(&stream_id);
            }
        } else {
            reg.flow.mark_closed();
            let reason = "downstream_backlog".to_owned();
            let _ = reg
                .inbound_tx
                .try_send(Queued::control(InboundStreamEvent::Overloaded));
            streams.remove(&stream_id);
            let _ = self
                .outbound_tx
                .try_send(Queued::control(TunnelFrame::StreamReset {
                    stream_id,
                    reason,
                }));
        }
        true
    }

    async fn drive_socket(
        &self,
        mut ws_sink: impl futures::Sink<AxumWsMessage> + Unpin,
        mut ws_stream: impl Stream<Item = Result<AxumWsMessage, axum::Error>> + Unpin,
        mut outbound_rx: mpsc::Receiver<Queued<TunnelFrame>>,
        mut shutdown_rx: mpsc::Receiver<()>,
    ) {
        // Poll both halves independently. A slow upload must not prevent a
        // response, a credit update or a superseding connection from arriving.
        let interval = Duration::from_secs(TUNNEL_IDLE_PING_INTERVAL_SECS);
        let probes = Mutex::new(VecDeque::with_capacity(IDLE_INTERVALS));
        let writer = async {
            let mut ping = tokio::time::interval_at(Instant::now() + interval, interval);
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut seq = 0;
            loop {
                let frame = tokio::select! {
                    _ = ping.tick() => {
                        seq += 1;
                        let sent_at_ms = now_epoch_ms();
                        let mut pending = probes.lock();
                        if pending.len() == IDLE_INTERVALS {
                            pending.pop_front();
                        }
                        pending.push_back((seq, sent_at_ms));
                        Queued::control(TunnelFrame::Ping { seq, sent_at_ms })
                    }
                    next = outbound_rx.recv() => match next {
                        Some(frame) => frame,
                        None => break,
                    },
                };
                let msg = AxumWsMessage::Binary(Bytes::from(frame.item.encode_binary()));
                if !matches!(
                    tokio::time::timeout(IDLE_TIMEOUT, ws_sink.send(msg)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        };
        let reader = async {
            let deadline = tokio::time::sleep(IDLE_TIMEOUT);
            tokio::pin!(deadline);
            let mut last_ping = None;
            loop {
                // A busy stream of malformed packets must not starve the timer.
                let next = tokio::select! {
                    biased;
                    _ = &mut deadline => break,
                    next = ws_stream.next() => next,
                };
                let Some(Ok(msg)) = next else { break };
                let parsed = match msg {
                    AxumWsMessage::Binary(bytes) => TunnelFrame::decode_ws_message(true, &bytes),
                    AxumWsMessage::Text(text) => {
                        TunnelFrame::decode_ws_message(false, text.as_bytes())
                    }
                    // Axum responds to WebSocket control pings automatically.
                    AxumWsMessage::Ping(_) | AxumWsMessage::Pong(_) => continue,
                    AxumWsMessage::Close(_) => break,
                };
                let active = match parsed {
                    Ok(TunnelFrame::Pong {
                        seq, sent_at_ms, ..
                    }) => {
                        let mut pending = probes.lock();
                        if let Some(i) = pending.iter().position(|p| *p == (seq, sent_at_ms)) {
                            pending.drain(..=i);
                            true
                        } else {
                            false
                        }
                    }
                    Ok(frame @ TunnelFrame::Ping { seq, sent_at_ms }) => {
                        self.handle_inbound_frame(frame);
                        let stamp = (seq, sent_at_ms);
                        if last_ping.is_some_and(|prev| prev >= stamp) {
                            continue;
                        }
                        last_ping = Some(stamp);
                        true
                    }
                    Ok(frame) => self.handle_inbound_frame(frame),
                    Err(_) => false,
                };
                if active {
                    self.last_inbound_ms
                        .store(now_epoch_ms(), Ordering::Release);
                    deadline.as_mut().reset(Instant::now() + IDLE_TIMEOUT);
                }
            }
        };
        tokio::select! {
            biased;
            _ = shutdown_rx.recv() => {}
            _ = writer => {}
            _ = reader => {}
        }
    }

    fn close_all_streams(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let drained: Vec<(u32, RegisteredStream)> = self.streams.lock().drain().collect();
        for (_, reg) in drained {
            reg.flow.mark_closed();
            let _ = reg
                .inbound_tx
                .try_send(Queued::control(InboundStreamEvent::TunnelClosed));
        }
        let _ = self.shutdown_tx.try_send(());
    }
}

#[derive(Debug, Default, Clone)]
pub struct TunnelHub {
    pub(crate) capacity: Arc<Capacity>,
    sessions: Arc<RwLock<HashMap<String, Arc<TunnelSession>>>>,
    upgrading: Arc<Mutex<HashMap<String, Uuid>>>,
}

/// Order authenticated attempts before their HTTP upgrades complete. Axum
/// drops the callback on a failed upgrade, releasing only that attempt.
pub(crate) struct PendingUpgrade {
    upgrading: Arc<Mutex<HashMap<String, Uuid>>>,
    id: Uuid,
    cred: VerifiedEnvironmentCredential,
    account: Account,
    tunnel_slot: Arc<Reservation>,
    update_restart: bool,
}

impl Drop for PendingUpgrade {
    fn drop(&mut self) {
        let mut upgrading = self.upgrading.lock();
        if upgrading.get(&self.cred.environment_id) == Some(&self.id) {
            upgrading.remove(&self.cred.environment_id);
        }
    }
}

impl TunnelHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, environment_id: &str) -> Option<Arc<TunnelSession>> {
        self.sessions
            .read()
            .get(environment_id)
            .filter(|s| !s.is_closed())
            .cloned()
    }

    /// Returns the total count of active non-closed reverse tunnel sessions without exposing any environment IDs.
    pub fn active_count(&self) -> usize {
        self.sessions
            .read()
            .values()
            .filter(|s| !s.is_closed())
            .count()
    }

    /// Returns the set of environment IDs with an active non-closed reverse tunnel (for private loopback admin view).
    pub fn active_environment_ids(&self) -> std::collections::HashSet<String> {
        self.sessions
            .read()
            .iter()
            .filter(|(_, s)| !s.is_closed())
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn disconnect_environment(&self, environment_id: &str) {
        self.upgrading.lock().remove(environment_id);
        if let Some(old) = self.sessions.write().remove(environment_id) {
            old.close_all_streams();
        }
    }

    /// Evicts a specific dead `TunnelSession` instance without disturbing any
    /// concurrent upgrade or newer replacement session that arrived mid-probe.
    pub(crate) fn evict_dead_session(&self, expected: &Arc<TunnelSession>) -> bool {
        let removed = {
            let mut sessions = self.sessions.write();
            if sessions
                .get(&expected.environment_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, expected))
            {
                sessions.remove(&expected.environment_id)
            } else {
                None
            }
        };
        if let Some(old) = removed {
            old.close_all_streams();
            true
        } else {
            false
        }
    }

    pub(crate) fn begin_upgrade(
        &self,
        cred: VerifiedEnvironmentCredential,
        update_restart: bool,
    ) -> Result<PendingUpgrade, Busy> {
        let account = self.capacity.account(&cred.user_id);
        // A replacement for the same device must still work at capacity.
        let tunnel_slot = match self.get(&cred.environment_id) {
            Some(old) if old.user_id == cred.user_id => old.tunnel_slot.clone(),
            _ => Arc::new(account.tunnel()?),
        };
        let id = Uuid::new_v4();
        self.upgrading
            .lock()
            .insert(cred.environment_id.clone(), id);
        Ok(PendingUpgrade {
            account,
            tunnel_slot,
            upgrading: self.upgrading.clone(),
            id,
            cred,
            update_restart,
        })
    }

    fn register(&self, session: Arc<TunnelSession>) -> bool {
        // HTTP upgrades can finish out of order after a network change.
        let mut sessions = self.sessions.write();
        if sessions
            .get(&session.environment_id)
            .is_some_and(|cur| cur.generation >= session.generation)
        {
            return false;
        }
        let old = sessions.insert(session.environment_id.clone(), session);
        drop(sessions);
        if let Some(prev) = old {
            prev.close_all_streams();
        }
        true
    }

    fn activate(
        &self,
        db: &LinkDatabase,
        upgrade: PendingUpgrade,
        outbound_tx: mpsc::Sender<Queued<TunnelFrame>>,
        shutdown_tx: mpsc::Sender<()>,
    ) -> Option<Arc<TunnelSession>> {
        // Serialize the authorization recheck and publication with competing
        // upgrades and unlink. No network I/O while holding the lock.
        let upgrading = self.upgrading.lock();
        let cred = &upgrade.cred;
        if upgrading.get(&cred.environment_id) != Some(&upgrade.id) {
            return None;
        }
        let generation = db
            .claim_tunnel_connect_generation(cred, upgrade.update_restart)
            .ok()??;
        let session = Arc::new(TunnelSession {
            environment_id: cred.environment_id.clone(),
            user_id: cred.user_id.clone(),
            generation,
            account: upgrade.account.clone(),
            tunnel_slot: upgrade.tunnel_slot.clone(),
            last_health: Default::default(),
            last_inbound_ms: AtomicI64::new(now_epoch_ms()),
            outbound_tx,
            shutdown_tx,
            next_stream_id: AtomicU32::new(1),
            streams: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });

        // Advertise the receive window before the session is visible to callers.
        session
            .outbound_tx
            .try_send(Queued::control(TunnelFrame::Hello {
                protocol_version: TUNNEL_PROTOCOL_VERSION,
                environment_id: session.environment_id.clone(),
                generation,
                initial_stream_window: DEFAULT_INITIAL_STREAM_WINDOW,
                response_flow_control: true,
            }))
            .ok()?;
        self.register(session.clone()).then_some(session)
    }

    pub(crate) async fn run_host_tunnel_socket(
        &self,
        db: LinkDatabase,
        upgrade: PendingUpgrade,
        ws: WebSocket,
        on_ready: impl FnOnce(Arc<TunnelSession>),
    ) -> Option<Arc<TunnelSession>> {
        let (outbound_tx, outbound_rx) = mpsc::channel::<Queued<TunnelFrame>>(512);
        let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>(1);
        let session = self.activate(&db, upgrade, outbound_tx, shutdown_tx)?;
        on_ready(Arc::clone(&session));

        let (ws_sink, ws_stream) = ws.split();
        session
            .drive_socket(ws_sink, ws_stream, outbound_rx, shutdown_rx)
            .await;
        session.close_all_streams();
        {
            let mut guard = self.sessions.write();
            if guard
                .get(&session.environment_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &session))
            {
                guard.remove(&session.environment_id);
            } else {
                return None;
            }
        }
        let _ = db.mark_tunnel_disconnected_if_generation(
            &session.user_id,
            &session.environment_id,
            session.generation,
        );
        Some(session)
    }

    /// Sends an internal JSON POST request (e.g., `/api/v1/cloud/mint` or `/api/v1/cloud/health`)
    /// directly over an environment's multiplexed tunnel and collects the response bytes.
    pub async fn post_json_over_tunnel(
        &self,
        environment_id: &str,
        path_and_query: &str,
        extra_headers: Vec<(String, String)>,
        json_body: Vec<u8>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), TunnelDispatchError> {
        self.dispatch_buffered_http(
            environment_id,
            "POST",
            path_and_query,
            {
                let mut h = vec![
                    ("content-type".to_string(), "application/json".to_string()),
                    ("accept".to_string(), "application/json".to_string()),
                ];
                h.extend(extra_headers);
                h
            },
            json_body,
            timeout,
        )
        .await
    }

    pub async fn dispatch_buffered_http(
        &self,
        environment_id: &str,
        method: &str,
        path_and_query: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), TunnelDispatchError> {
        let Some(session) = self.get(environment_id) else {
            return Err(TunnelDispatchError::Offline);
        };
        // A full set of long-lived client sockets cannot occupy the
        // short-lived pool for signed health, mint and webhook exchanges.
        let slot = session
            .account
            .internal()
            .map_err(TunnelDispatchError::Busy)?;
        let mut stream = session.register_stream(slot)?;

        let fut = async {
            let end_on_start = body.is_empty();
            session
                .send_frame(TunnelFrame::HttpRequestStart {
                    stream_id: stream.stream_id,
                    method: method.to_string(),
                    path_and_query: path_and_query.to_string(),
                    headers,
                    end_stream: end_on_start,
                })
                .await?;
            if !end_on_start {
                stream.send_http_request_body_chunk(&body, true).await?;
            }

            let mut status: Option<u16> = None;
            let mut out = Vec::new();
            let mut buffered: Option<Reservation> = None;
            while let Some(evt) = stream.recv().await {
                match evt {
                    InboundStreamEvent::HttpResponseStart {
                        status: st,
                        end_stream,
                        ..
                    } => {
                        status = Some(st);
                        if end_stream {
                            break;
                        }
                    }
                    InboundStreamEvent::HttpResponseBody { data, end_stream } => {
                        if out.len().saturating_add(data.len()) > 4 * 1_048_576 {
                            return Err(TunnelDispatchError::Protocol(
                                "internal tunnel response exceeded 4 MiB cap".to_string(),
                            ));
                        }
                        if !data.is_empty() {
                            if let Some(charge) = stream.delivering.take() {
                                if let Some(total) = buffered.as_mut() {
                                    total.merge(charge);
                                } else {
                                    buffered = Some(charge);
                                }
                            }
                            out.extend_from_slice(&data);
                        }
                        if end_stream {
                            break;
                        }
                    }
                    InboundStreamEvent::Overloaded => {
                        return Err(TunnelDispatchError::ResponseBusy)
                    }
                    InboundStreamEvent::Reset { reason } => {
                        return Err(TunnelDispatchError::Protocol(reason));
                    }
                    InboundStreamEvent::TunnelClosed => {
                        return Err(TunnelDispatchError::Offline);
                    }
                    _ => {}
                }
            }
            let Some(st) = status else {
                return Err(TunnelDispatchError::Protocol(
                    "tunnel closed before HttpResponseStart".to_string(),
                ));
            };
            Ok((st, out))
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| TunnelDispatchError::Timeout)?
    }
}

#[derive(Debug)]
pub enum TunnelDispatchError {
    Busy(Busy),
    // The host may already have executed a write. The client must check
    // the original receipt rather than treating this as an admission failure.
    ResponseBusy,
    Offline,
    Timeout,
    Protocol(String),
}

impl From<TunnelDispatchError> for ApiError {
    fn from(err: TunnelDispatchError) -> Self {
        match err {
            TunnelDispatchError::Busy(busy) => busy.into(),
            TunnelDispatchError::ResponseBusy => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "tunnel_response_busy",
                "tunnel_response_busy",
                "Host result unavailable. Check the original receipt.",
            ),
            TunnelDispatchError::Offline => {
                ApiError::tunnel_unavailable("tunnel_down", None, "Host tunnel closed.")
            }
            TunnelDispatchError::Timeout => ApiError::tunnel_timeout("Tunnel request timed out."),
            TunnelDispatchError::Protocol(reason) => {
                ApiError::tunnel_unavailable("origin_unreachable", None, reason)
            }
        }
    }
}

/// Streams a live HTTP response body from an `ActiveTunnelStream` directly into an Axum `Body`.
/// Holding `ActiveTunnelStream` inside the stream guarantees `StreamReset` cleanup if the client drops!
pub struct TunnelHttpResponseStream {
    stream: ActiveTunnelStream,
    done: bool,
}

impl TunnelHttpResponseStream {
    pub fn new(stream: ActiveTunnelStream, already_done: bool) -> Self {
        Self {
            stream,
            done: already_done,
        }
    }
}

impl Stream for TunnelHttpResponseStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            match self.stream.poll_recv_event(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.done = true;
                    return Poll::Ready(None);
                }
                Poll::Ready(Some(evt)) => match evt {
                    InboundStreamEvent::HttpResponseBody { data, end_stream } => {
                        if end_stream {
                            self.done = true;
                        }
                        if data.is_empty() && end_stream {
                            return Poll::Ready(None);
                        }
                        if !data.is_empty() {
                            return Poll::Ready(Some(Ok(Bytes::from(data))));
                        }
                    }
                    InboundStreamEvent::Overloaded => {
                        self.done = true;
                        return Poll::Ready(Some(Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            "downstream_backlog",
                        ))));
                    }
                    InboundStreamEvent::Reset { reason } => {
                        self.done = true;
                        return Poll::Ready(Some(Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            reason,
                        ))));
                    }
                    InboundStreamEvent::TunnelClosed => {
                        self.done = true;
                        return Poll::Ready(Some(Err(std::io::Error::new(
                            std::io::ErrorKind::BrokenPipe,
                            "host tunnel disconnected",
                        ))));
                    }
                    _ => {}
                },
            }
        }
    }
}

///Forwards a streaming HTTP request over an `ActiveTunnelStream` and builds the streaming Axum `Response`.
pub async fn forward_streaming_http_over_tunnel(
    session: Arc<TunnelSession>,
    method: String,
    path_and_query: String,
    headers: Vec<(String, String)>,
    req_body: Body,
) -> Result<Response, ApiError> {
    let mut tunnel_stream = session.open_stream()?;
    let stream_id = tunnel_stream.stream_id;

    let is_long_rpc = path_and_query == "/api/v1/rpc"
        || path_and_query.starts_with("/api/v1/rpc?")
        || path_and_query.ends_with("/api/v1/rpc");
    let header_timeout = if is_long_rpc {
        Duration::from_secs(30 * 60)
    } else {
        Duration::from_secs(60)
    };

    session
        .send_frame(TunnelFrame::HttpRequestStart {
            stream_id,
            method,
            path_and_query,
            headers,
            end_stream: false,
        })
        .await?;

    // The host receives the complete upload before starting a response.
    let mut body_stream = req_body.into_data_stream();
    while let Some(chunk_res) = tokio::time::timeout(IDLE_TIMEOUT, body_stream.next())
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::REQUEST_TIMEOUT,
                "upload_idle",
                "upload_idle",
                "Request body stalled.",
            )
        })?
    {
        let chunk = chunk_res.map_err(|e| ApiError::bad_request("invalid_body", e.to_string()))?;
        if !chunk.is_empty() {
            tunnel_stream
                .send_http_request_body_chunk(&chunk, false)
                .await?;
        }
    }
    tunnel_stream
        .send_http_request_body_chunk(&[], true)
        .await?;

    // Await HttpResponseStart
    let start_evt = tokio::time::timeout(header_timeout, tunnel_stream.recv())
        .await
        .map_err(|_| ApiError::tunnel_timeout("Timed out waiting for host HTTP response headers."))?
        .ok_or_else(|| {
            ApiError::tunnel_unavailable(
                "tunnel_down",
                None,
                "Host tunnel closed before sending response.",
            )
        })?;

    match start_evt {
        InboundStreamEvent::HttpResponseStart {
            status,
            headers: res_headers,
            end_stream,
        } => {
            let status_code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut header_map = HeaderMap::new();
            for (k, v) in res_headers {
                if is_hop_by_hop_header(&k) {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    header_map.append(name, val);
                }
            }
            let body = if end_stream {
                tunnel_stream.finished_cleanly = true;
                Body::empty()
            } else {
                Body::from_stream(TunnelHttpResponseStream::new(tunnel_stream, false))
            };
            let mut response = Response::new(body);
            *response.status_mut() = status_code;
            *response.headers_mut() = header_map;
            Ok(response)
        }
        InboundStreamEvent::Overloaded => Err(TunnelDispatchError::ResponseBusy.into()),
        InboundStreamEvent::Reset { reason } => Err(ApiError::tunnel_unavailable(
            "origin_unreachable",
            None,
            format!("Host reset stream: {reason}"),
        )),
        _ => Err(ApiError::tunnel_unavailable(
            "invalid_response",
            None,
            "Unexpected tunnel frame awaiting HTTP response start.",
        )),
    }
}

/// Bridges an upgraded client `WebSocket` bidirectionally with an already-acknowledged `ActiveTunnelStream`.
pub async fn bridge_client_websocket_over_tunnel(
    mut client_ws: WebSocket,
    mut tunnel_stream: ActiveTunnelStream,
) {
    // A stalled reader can otherwise hold a retired session and its queued
    // frames forever, even after the host has already reconnected.
    async fn send_to_client(ws: &mut WebSocket, msg: AxumWsMessage) -> bool {
        matches!(
            tokio::time::timeout(IDLE_TIMEOUT, ws.send(msg)).await,
            Ok(Ok(()))
        )
    }
    loop {
        tokio::select! {
            maybe_client = client_ws.recv() => {
                let Some(Ok(msg)) = maybe_client else {
                    tunnel_stream.send_ws_close(Some(1000), None).await;
                    break;
                };
                match msg {
                    AxumWsMessage::Text(text) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Text, text.as_bytes().to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Binary(bin) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Binary, bin.to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Ping(data) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Ping, data.to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Pong(data) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Pong, data.to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Close(close_opt) => {
                        let (code, reason) = match close_opt {
                            Some(cf) => (Some(cf.code), Some(cf.reason.to_string())),
                            None => (Some(1000), None),
                        };
                        tunnel_stream.send_ws_close(code, reason).await;
                        break;
                    }
                }
            }
            maybe_tunnel = tunnel_stream.recv() => {
                let Some(evt) = maybe_tunnel else {
                    send_to_client(&mut client_ws, AxumWsMessage::Close(None)).await;
                    break;
                };
                match evt {
                    InboundStreamEvent::WsFrame { frame_kind, data } => {
                        let out_msg = match frame_kind {
                            WsTunnelFrameKind::Text => match String::from_utf8(data) {
                                Ok(s) => AxumWsMessage::Text(s.into()),
                                Err(e) => AxumWsMessage::Binary(Bytes::from(e.into_bytes())),
                            },
                            WsTunnelFrameKind::Binary => AxumWsMessage::Binary(Bytes::from(data)),
                            WsTunnelFrameKind::Ping => AxumWsMessage::Ping(Bytes::from(data)),
                            WsTunnelFrameKind::Pong => AxumWsMessage::Pong(Bytes::from(data)),
                        };
                        if !send_to_client(&mut client_ws, out_msg).await {
                            break;
                        }
                    }
                    InboundStreamEvent::WsClose { code, reason } => {
                        let cf = code.map(|c| CloseFrame {
                            code: c,
                            reason: reason.unwrap_or_default().into(),
                        });
                        send_to_client(&mut client_ws, AxumWsMessage::Close(cf)).await;
                        break;
                    }
                    InboundStreamEvent::Overloaded | InboundStreamEvent::Reset { .. } | InboundStreamEvent::TunnelClosed => {
                        send_to_client(&mut client_ws, AxumWsMessage::Close(None)).await;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "sec-websocket-key"
            | "sec-websocket-version"
            | "sec-websocket-extensions"
            | "sec-websocket-accept"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    fn link(db: &LinkDatabase, id: &str) -> VerifiedEnvironmentCredential {
        let url = crate::PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap();
        let (token, _) = db
            .upsert_environment_link_and_credential(
                "user",
                id,
                id,
                "key",
                &url.environment_endpoint(id),
                false,
                true,
                false,
                &serde_json::json!({"label":id}),
                None,
                false,
            )
            .unwrap()
            .unwrap();
        db.verify_environment_credential(&token).unwrap().unwrap()
    }

    fn activate(
        hub: &TunnelHub,
        db: &LinkDatabase,
        pending: PendingUpgrade,
    ) -> Option<mpsc::Receiver<Queued<TunnelFrame>>> {
        let (tx, mut rx) = mpsc::channel(8);
        let session = hub.activate(db, pending, tx, mpsc::channel(1).0)?;
        assert!(
            matches!(rx.try_recv().map(|entry| entry.item), Ok(TunnelFrame::Hello { generation, .. }) if generation==session.generation)
        );
        Some(rx)
    }

    #[test]
    fn aborted_superseded_and_revoked_upgrades_cannot_publish_a_connection() {
        let temp = tempfile::tempdir().unwrap();
        let db = LinkDatabase::open(&temp.path().join("link.sqlite")).unwrap();
        let hub = TunnelHub::new();
        let cred = link(&db, "host");
        let old = hub.begin_upgrade(cred.clone(), false).unwrap();
        let newer = hub.begin_upgrade(cred.clone(), false).unwrap();
        assert!(activate(&hub, &db, old).is_none());
        let _rx = activate(&hub, &db, newer).unwrap();
        let current = hub.get("host").unwrap();
        assert_eq!(current.generation, 1);
        drop(hub.begin_upgrade(cred.clone(), false).unwrap());
        assert!(hub.upgrading.lock().is_empty());
        assert_eq!(
            db.list_environments_for_user("user").unwrap()[0].generation,
            1
        );
        assert!(!current.is_closed());
        let rotated = hub.begin_upgrade(cred.clone(), false).unwrap();
        let fresh = link(&db, "host");
        assert!(activate(&hub, &db, rotated).is_none());
        assert!(!current.is_closed());
        let revoked = hub.begin_upgrade(fresh, false).unwrap();
        db.unlink_environment("user", "host").unwrap();
        assert!(activate(&hub, &db, revoked).is_none());
        hub.disconnect_environment("host");
        assert!(current.is_closed());
        assert_eq!(hub.active_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn discovery_limits_parallel_probes_and_rechecks_links_at_the_shared_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let config = crate::ServerConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            temp.path().join("db"),
            temp.path().join("key"),
            crate::PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap(),
        );
        let db = LinkDatabase::open(&config.db_path).unwrap();
        let signer = crate::CloudMintSigner::load_or_generate(&config.signing_key_path).unwrap();
        let state = crate::AppState::new(config, signer, db.clone());
        let hub = &state.tunnel_hub;
        let mut out = Vec::new();
        for host in ["a", "b", "c", "d", "e", "f"] {
            let pending = hub.begin_upgrade(link(&db, host), false).unwrap();
            out.push(activate(hub, &db, pending).unwrap());
        }
        let discovery = crate::routes::discover_environments(&state, "user");
        tokio::pin!(discovery);
        assert!(discovery.as_mut().now_or_never().is_none());
        assert_eq!(out.iter().filter(|rx| !rx.is_empty()).count(), 4);
        db.unlink_environment("user", "a").unwrap();
        // Keep `b`, `c`, `d` occupying 3 of the 4 probe slots until the 2.5s probe
        // deadline so `e` and `f` only start at t = 2.5s and are dropped unfinished
        // at the shared 3.0s discovery budget (preserving their live tunnels), while
        // silent half-open tunnels `c` and `d` are evicted and reported offline.
        hub.disconnect_environment("a");
        hub.disconnect_environment("b");
        if let Some(e) = hub.get("e") {
            *e.last_health.lock().await = Some(Instant::now());
        }
        tokio::time::advance(Duration::from_secs(3)).await;
        let items = discovery.now_or_never().unwrap().unwrap().environments;
        assert_eq!(items.len(), 5);
        assert!(!items.iter().any(|r| r.environment_id == "a"));
        for dead in ["b", "c", "d"] {
            let row = items.iter().find(|r| r.environment_id == dead).unwrap();
            assert_eq!(row.status, "offline", "host {dead} should report offline");
            assert!(
                hub.get(dead).is_none(),
                "dead tunnel {dead} must be evicted"
            );
        }
        let c_row = items.iter().find(|r| r.environment_id == "c").unwrap();
        assert_eq!(c_row.endpoint_failure.as_deref(), Some("timeout"));
        assert_eq!(c_row.offline_reason.as_deref(), Some("health_timeout"));
        let e_row = items.iter().find(|r| r.environment_id == "e").unwrap();
        assert_eq!(e_row.status, "online");
        for item in items {
            assert_eq!(item.descriptor.unwrap()["label"], item.environment_id);
            if let Some(s) = hub.get(&item.environment_id) {
                assert!(s.streams.lock().is_empty());
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn unfinished_queued_probes_at_shared_deadline_do_not_evict_unprobed_tunnels() {
        let temp = tempfile::tempdir().unwrap();
        let config = crate::ServerConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            temp.path().join("db"),
            temp.path().join("key"),
            crate::PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap(),
        );
        let db = LinkDatabase::open(&config.db_path).unwrap();
        let signer = crate::CloudMintSigner::load_or_generate(&config.signing_key_path).unwrap();
        let state = crate::AppState::new(config, signer, db.clone());
        let hub = &state.tunnel_hub;
        let mut _out = Vec::new();
        for host in ["a", "b", "c", "d", "e", "f"] {
            let pending = hub.begin_upgrade(link(&db, host), false).unwrap();
            _out.push(activate(hub, &db, pending).unwrap());
        }
        let discovery = crate::routes::discover_environments(&state, "user");
        tokio::pin!(discovery);
        assert!(discovery.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(3)).await;
        let items = discovery.now_or_never().unwrap().unwrap().environments;
        // First 4 silent tunnels finished their 2.5s probe and were evicted;
        // `e` and `f` only ran for 0.5s before the 3.0s shared deadline and stay online.
        for dead in ["a", "b", "c", "d"] {
            assert_eq!(
                items
                    .iter()
                    .find(|r| r.environment_id == dead)
                    .unwrap()
                    .status,
                "offline"
            );
            assert!(hub.get(dead).is_none());
        }
        for unprobed in ["e", "f"] {
            assert_eq!(
                items
                    .iter()
                    .find(|r| r.environment_id == unprobed)
                    .unwrap()
                    .status,
                "online"
            );
            assert!(hub
                .get(unprobed)
                .is_some_and(|s| s.streams.lock().is_empty()));
        }
    }

    fn session() -> (Arc<TunnelSession>, mpsc::Receiver<Queued<TunnelFrame>>) {
        let (outbound_tx, rx) = mpsc::channel(1);
        let (shutdown_tx, _) = mpsc::channel(1);
        let account = Arc::new(Capacity::default()).account("test");
        let session = Arc::new(TunnelSession {
            tunnel_slot: Arc::new(account.tunnel().unwrap()),
            account,
            last_health: Default::default(),
            last_inbound_ms: AtomicI64::new(0),
            environment_id: "test".into(),
            user_id: "test".into(),
            generation: 1,
            outbound_tx,
            shutdown_tx,
            next_stream_id: AtomicU32::new(1),
            streams: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });
        (session, rx)
    }

    #[test]
    fn full_account_can_replace_an_existing_tunnel_but_not_add_one() {
        let temp = tempfile::tempdir().unwrap();
        let db = LinkDatabase::open(&temp.path().join("link.sqlite")).unwrap();
        let hub = TunnelHub::new();
        let cred = link(&db, "host");
        let pending = hub.begin_upgrade(cred.clone(), false).unwrap();
        let _rx = activate(&hub, &db, pending).unwrap();
        let account = hub.capacity.account("user");
        let mut slots = Vec::new();
        while let Ok(slot) = account.tunnel() {
            slots.push(slot);
        }
        assert!(matches!(
            hub.begin_upgrade(link(&db, "extra"), false),
            Err(Busy::Account)
        ));
        let replacement = hub.begin_upgrade(cred, false).unwrap();
        let _new_rx = activate(&hub, &db, replacement).unwrap();
        assert_eq!(hub.get("host").unwrap().generation, 2);
        drop(slots);
        hub.disconnect_environment("host");
        assert_eq!(hub.capacity.snapshot().reserved_tunnels, 0);
    }

    #[tokio::test]
    async fn dropped_queue_cancelled_upload_and_slow_reader_return_all_capacity() {
        let (session, mut rx) = session();
        let total = session.account.capacity();
        let stream = session.open_stream().unwrap();
        let id = stream.stream_id;
        session.handle_inbound_frame(TunnelFrame::HttpResponseBody {
            stream_id: id,
            data: vec![42; 8192],
            end_stream: false,
        });
        session.handle_inbound_frame(TunnelFrame::StreamReset {
            stream_id: id,
            reason: "cancelled".into(),
        });
        // The reader still owns the undelivered bytes after deregistration.
        assert!(total.snapshot().queued_bytes >= 8192);
        drop(stream);
        assert_eq!(total.snapshot().queued_bytes, 0);
        let stream = session.open_stream().unwrap();
        stream
            .send_http_request_body_chunk(&[3; 2048], false)
            .await
            .unwrap();
        let reserved = total.snapshot().queued_bytes;
        assert!(reserved >= 2048);
        assert!(stream
            .send_http_request_body_chunk(&[7; 2048], false)
            .now_or_never()
            .is_none());
        assert_eq!(total.snapshot().queued_bytes, reserved);
        drop(rx.recv().await);
        assert_eq!(total.snapshot().queued_bytes, 0);
        drop(stream);
        assert_eq!(total.snapshot().active_streams, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_request_body_cannot_pin_a_stream_forever() {
        let (session, mut out) = session();
        let request = forward_streaming_http_over_tunnel(
            session.clone(),
            "POST".into(),
            "/".into(),
            vec![],
            Body::from_stream(futures::stream::pending::<Result<Bytes, std::io::Error>>()),
        );
        tokio::pin!(request);
        assert!(request.as_mut().now_or_never().is_none());
        let _ = out.recv().await.unwrap();
        tokio::time::advance(IDLE_TIMEOUT).await;
        assert_eq!(
            request.await.unwrap_err().status,
            StatusCode::REQUEST_TIMEOUT
        );
        assert!(session.streams.lock().is_empty());
    }

    #[tokio::test]
    async fn a_response_rejected_after_dispatch_is_not_an_offline_or_unstarted_write() {
        let hub = TunnelHub::new();
        let (host, mut frames) = session();
        hub.register(host.clone());
        let exchange = hub.dispatch_buffered_http(
            "test",
            "POST",
            "/hook",
            vec![],
            vec![],
            Duration::from_secs(2),
        );
        tokio::pin!(exchange);
        assert!(exchange.as_mut().now_or_never().is_none());
        let TunnelFrame::HttpRequestStart { stream_id, .. } = frames.recv().await.unwrap().item
        else {
            panic!("missing start")
        };
        let guard = host.account.enqueue(32 * 1024 * 1024).unwrap();
        host.handle_inbound_frame(TunnelFrame::HttpResponseStart {
            stream_id,
            status: 200,
            headers: vec![],
            end_stream: true,
        });
        let outcome = exchange.await.unwrap_err();
        assert!(matches!(outcome, TunnelDispatchError::ResponseBusy));
        assert_eq!(
            ApiError::from(outcome).status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(matches!(
            frames.recv().await.unwrap().item,
            TunnelFrame::StreamReset { .. }
        ));
        let mut stream = host.open_stream().unwrap();
        stream.send_ws_close(Some(1000), None).await;
        assert!(matches!(
            frames.recv().await.unwrap().item,
            TunnelFrame::WsClose { .. }
        ));
        drop(guard);
    }

    #[test]
    fn late_socket_upgrade_cannot_replace_a_newer_tunnel() {
        let hub = TunnelHub::new();
        let (mut current, _) = session();
        Arc::get_mut(&mut current).unwrap().generation = 2;
        assert!(hub.register(current.clone()));
        assert!(!hub.register(session().0));
        assert!(!current.is_closed());
        assert!(Arc::ptr_eq(&hub.get("test").unwrap(), &current));
    }

    #[tokio::test]
    async fn blocked_upload_does_not_stop_inbound_data_or_shutdown() {
        let (mut session, out) = session();
        let (shutdown, close) = mpsc::channel(1);
        Arc::get_mut(&mut session).unwrap().shutdown_tx = shutdown;
        let mut stream = session.open_stream().unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let (started, mut sending) = mpsc::channel(1);
        let sink = futures::sink::unfold((), move |_, _| {
            started.try_send(()).unwrap();
            std::future::pending::<Result<(), ()>>()
        });
        let source = futures::stream::poll_fn(|cx| rx.poll_recv(cx));
        session
            .send_frame(TunnelFrame::Ping {
                seq: 1,
                sent_at_ms: 0,
            })
            .await
            .unwrap();
        let drive = session.drive_socket(sink, source, out, close);
        tokio::pin!(drive);
        tokio::select! {
            _ = &mut drive => panic!("socket closed before upload"),
            Some(()) = sending.recv() => {}
        }
        let response = TunnelFrame::HttpResponseStart {
            stream_id: stream.stream_id,
            status: 200,
            headers: vec![],
            end_stream: true,
        };
        tx.try_send(Ok(AxumWsMessage::Binary(response.encode_binary().into())))
            .unwrap();
        assert!(drive.as_mut().now_or_never().is_none());
        assert!(matches!(
            stream.recv().now_or_never(),
            Some(Some(InboundStreamEvent::HttpResponseStart {
                status: 200,
                ..
            }))
        ));
        session.close_all_streams();
        assert!(drive.as_mut().now_or_never().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn idle_deadline_only_moves_for_live_protocol_traffic() {
        let (session, out) = session();
        let (_shutdown, close) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::channel(8);
        let source = futures::stream::poll_fn(|cx| rx.poll_recv(cx));
        let (sink, mut sent) = futures::channel::mpsc::unbounded();
        let drive = session.drive_socket(sink, source, out, close);
        tokio::pin!(drive);
        assert!(drive.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(25)).await;
        assert!(drive.as_mut().now_or_never().is_none());
        let Some(AxumWsMessage::Binary(msg)) = sent.next().now_or_never().unwrap() else {
            panic!("missing relay ping");
        };
        let TunnelFrame::Ping { seq, sent_at_ms } = TunnelFrame::decode_binary(&msg).unwrap()
        else {
            panic!("expected a relay ping");
        };
        // The first probe reply can legitimately arrive after a newer Ping.
        tokio::time::advance(Duration::from_secs(30)).await;
        let pong = TunnelFrame::Pong {
            seq,
            sent_at_ms,
            echoed_at_ms: sent_at_ms,
        };
        let reply = AxumWsMessage::Binary(pong.encode_binary().into());
        tx.try_send(Ok(reply.clone())).unwrap();
        assert!(drive.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(74)).await;
        assert!(drive.as_mut().now_or_never().is_none());
        // Keep compatibility with old hosts that send their own application Ping.
        let ping = TunnelFrame::Ping {
            seq: 1,
            sent_at_ms: 1000,
        };
        tx.try_send(Ok(AxumWsMessage::Text(
            serde_json::to_string(&ping).unwrap().into(),
        )))
        .unwrap();
        assert!(drive.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(74)).await;
        for msg in [
            reply,
            AxumWsMessage::Text("broken".into()),
            AxumWsMessage::Ping(Bytes::new()),
            AxumWsMessage::Pong(Bytes::new()),
            AxumWsMessage::Binary(ping.encode_binary().into()),
            AxumWsMessage::Binary(
                TunnelFrame::StreamWindowUpdate {
                    stream_id: 999,
                    delta_bytes: 42,
                }
                .encode_binary()
                .into(),
            ),
        ] {
            tx.try_send(Ok(msg)).unwrap();
        }
        assert!(drive.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            drive.as_mut().now_or_never().is_some(),
            "invalid traffic kept the tunnel alive"
        );
    }

    #[tokio::test]
    async fn oversized_ws_message_does_not_wait_for_credit_it_cannot_receive() {
        let (session, mut out) = session();
        let stream = session.open_stream().unwrap();
        let data = vec![42; DEFAULT_INITIAL_STREAM_WINDOW as usize + 1];
        assert!(matches!(
            stream
                .send_ws_frame(WsTunnelFrameKind::Binary, data)
                .now_or_never(),
            Some(Err(_))
        ));
        assert!(out.try_recv().is_err());
        assert_eq!(
            stream.flow.window.lock().send_available(),
            DEFAULT_INITIAL_STREAM_WINDOW
        );
    }

    #[tokio::test]
    async fn congested_outbox_preserves_body_and_window_credit() {
        let (session, mut out) = session();
        let stream = session.open_stream().unwrap();
        let id = stream.stream_id;
        let mut body = TunnelHttpResponseStream::new(stream, false);
        session.handle_inbound_frame(TunnelFrame::Ping {
            seq: 1,
            sent_at_ms: 0,
        });
        let delta = DEFAULT_INITIAL_STREAM_WINDOW / 2;
        for i in 1..=2 {
            session.handle_inbound_frame(TunnelFrame::HttpResponseBody {
                stream_id: id,
                data: vec![i; delta as usize / 2],
                end_stream: false,
            });
        }
        assert_eq!(body.next().await.unwrap().unwrap()[0], 1);
        // Cancel one poll while the return path is full.
        let chunk = body.next().now_or_never();
        assert!(matches!(
            out.try_recv().map(|entry| entry.item),
            Ok(TunnelFrame::Pong { seq: 1, .. })
        ));
        let delivered = chunk.unwrap_or_else(|| body.next().now_or_never().unwrap());
        assert_eq!(delivered.unwrap().unwrap()[0], 2);
        assert_eq!(
            out.try_recv().unwrap().item,
            TunnelFrame::StreamWindowUpdate {
                stream_id: id,
                delta_bytes: delta,
            }
        );
        assert!(body.next().now_or_never().is_none());
        assert!(out.try_recv().is_err());
    }

    #[tokio::test]
    async fn stalled_legacy_download_resets_only_its_own_stream() {
        let (session, mut out) = session();
        let slow = session.open_stream().unwrap();
        let mut fast = session.open_stream().unwrap();
        for _ in 0..=256 {
            session.handle_inbound_frame(TunnelFrame::HttpResponseBody {
                stream_id: slow.stream_id,
                data: vec![0; 64 * 1024],
                end_stream: false,
            });
        }
        assert!(
            matches!(out.try_recv().map(|entry| entry.item), Ok(TunnelFrame::StreamReset { stream_id, .. }) if stream_id == slow.stream_id)
        );
        session.handle_inbound_frame(TunnelFrame::Ping {
            seq: 2,
            sent_at_ms: 0,
        });
        assert!(matches!(
            out.try_recv().map(|entry| entry.item),
            Ok(TunnelFrame::Pong { seq: 2, .. })
        ));
        session.handle_inbound_frame(TunnelFrame::WsFrame {
            stream_id: fast.stream_id,
            frame_kind: WsTunnelFrameKind::Text,
            data: vec![42],
        });
        assert!(
            matches!(fast.recv().await, Some(InboundStreamEvent::WsFrame {data, ..}) if data == [42])
        );
        let mut body = TunnelHttpResponseStream::new(slow, false);
        while let Some(chunk) = body.next().await {
            if chunk.is_err() {
                return;
            }
        }
        panic!("a truncated response must not be treated as complete");
    }
}
