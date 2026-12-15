#![forbid(unsafe_code)]
//! Tracking channel to the Trukari daemon, `docs/tracking-channel.md`.
//!
//! Like the UDP sender, the game thread only uses `try_lock`, `try_send` and
//! `notify_one`. One background thread runs a small Tokio runtime, so every
//! connect, read and write can be cancelled: nothing can keep the thread
//! alive when the game unloads the plugin.

mod protocol;

use std::collections::VecDeque;
use std::io;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc};
use tokio::time::{MissedTickBehavior, sleep, sleep_until, timeout};

use crate::events::GameEvent;
use crate::overspeed::Limits;
use crate::snapshot::{self, BusRoute, Envelope, JobRecord, SessionMeta, Snapshot};
use crate::worker::{supervise, unix_ms};
use protocol::{Bad, Handshake, next_frame};

const PORT: u16 = 28459;
const CONNECT: Duration = Duration::from_secs(1);
const HELLO: Duration = Duration::from_secs(3);
const WRITE: Duration = Duration::from_secs(2);
const RECONNECT: Duration = Duration::from_secs(2);
const STATE_INTERVAL: Duration = Duration::from_millis(100);
/// Time for the goodbye when the game closes the plugin.
const GOODBYE: Duration = Duration::from_millis(250);
/// How long `shutdown` waits for the thread before detaching it.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
/// Records kept until the daemon confirms them.
const MAX_RECORDS: usize = 256;

/// Something that must not get lost, unlike the state.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum Record {
    Event { event: GameEvent },
    Job { job: Option<Box<JobRecord>> },
    Bus { bus: Option<BusRoute> },
}

#[derive(Serialize)]
struct RecordMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    rec: u64,
    #[serde(flatten)]
    record: &'a Record,
}

#[derive(Serialize)]
struct SessionMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    sid: u32,
    game: &'a str,
    game_ver: &'a str,
    plugin_ver: &'static str,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum FromDaemon {
    Settings { ceiling_kmh: f64, car_ceiling_kmh: f64, grace_s: f64 },
    Ack { rec: u64 },
    #[serde(other)]
    Unknown,
}

/// Newest value for the game thread; it looks at the flag on every frame.
struct Mailbox<T> {
    full: AtomicBool,
    value: Mutex<Option<T>>,
}

impl<T> Mailbox<T> {
    const fn new() -> Self {
        Self { full: AtomicBool::new(false), value: Mutex::new(None) }
    }

    fn put(&self, value: T) {
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
        self.full.store(true, Ordering::Release);
    }

    /// Never waits; a value that is being written is taken next time.
    fn take(&self) -> Option<T> {
        if !self.full.load(Ordering::Acquire) {
            return None;
        }
        let mut value = match self.value.try_lock() {
            Ok(v) => v,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        self.full.store(false, Ordering::Release);
        value.take()
    }
}

struct Shared {
    latest: Mutex<(Snapshot, Instant)>,
    stop: AtomicBool,
    wake: Notify,
    stopping: Notify,
    limits: Mailbox<Limits>,
    log: Mailbox<String>,
}

/// Game-thread handle.
pub struct Link {
    shared: Arc<Shared>,
    records: mpsc::Sender<(u64, Record)>,
    last_record: u64,
    done: std::sync::mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

pub fn start(meta: SessionMeta, initial: Snapshot) -> io::Result<Link> {
    start_at(meta, initial, Address::all())
}

fn start_at(meta: SessionMeta, initial: Snapshot, addresses: Vec<Address>) -> io::Result<Link> {
    let shared = Arc::new(Shared {
        latest: Mutex::new((initial, Instant::now())),
        stop: AtomicBool::new(false),
        wake: Notify::new(),
        stopping: Notify::new(),
        limits: Mailbox::new(),
        log: Mailbox::new(),
    });
    let (records, incoming) = mpsc::channel(MAX_RECORDS);
    let (done_tx, done) = std::sync::mpsc::sync_channel(1);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut worker = Worker {
        shared: Arc::clone(&shared),
        meta,
        addresses,
        incoming,
        records: VecDeque::new(),
        seq: 0,
        last_problem: None,
    };
    let thread = thread::Builder::new().name("aigakira-tracking".to_owned()).spawn(move || {
        let shared = Arc::clone(&worker.shared);
        // The worker lives outside, so a panic loses no records.
        supervise(&shared.stop, || runtime.block_on(worker.run()));
        drop(runtime);
        let _ = done_tx.try_send(());
    })?;
    Ok(Link { shared, records, last_record: 0, done, thread: Some(thread) })
}

impl Link {
    /// Hands over the newest snapshot without waiting. `false` if the worker
    /// was copying at that moment; the next frame has the same data again.
    pub fn publish(&self, snapshot: &Snapshot, wake: bool) -> bool {
        let mut latest = match self.shared.latest.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        *latest = (*snapshot, Instant::now());
        drop(latest);
        if wake {
            self.shared.wake.notify_one();
        }
        true
    }

    /// Queues a record. If the queue is full it is lost, and the daemon sees
    /// the gap in the numbers.
    pub fn record(&mut self, record: Record) {
        self.last_record = self.last_record.wrapping_add(1);
        let _ = self.records.try_send((self.last_record, record));
        self.shared.wake.notify_one();
    }

    /// New speed limits from the daemon, once.
    pub fn take_limits(&self) -> Option<Limits> {
        self.shared.limits.take()
    }

    /// Line for the game log, once.
    pub fn take_log(&self) -> Option<String> {
        self.shared.log.take()
    }

    /// Says goodbye and ends the thread. `true` if it is gone.
    pub fn shutdown(mut self) -> bool {
        self.stop();
        match self.done.recv_timeout(SHUTDOWN_GRACE) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => false,
            _ => self.thread.take().is_some_and(|t| t.join().is_ok()),
        }
    }

    fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.notify_one();
        self.shared.stopping.notify_one();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop();
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[derive(Clone, Debug)]
enum Address {
    #[cfg(windows)]
    Pipe(String),
    #[cfg(unix)]
    Unix(std::path::PathBuf),
    Tcp(u16),
}

impl Address {
    #[cfg(windows)]
    fn all() -> Vec<Self> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let user: String = user.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        vec![Self::Pipe(format!(r"\\.\pipe\trukari-tracking-{user}")), Self::Tcp(PORT)]
    }

    #[cfg(unix)]
    fn all() -> Vec<Self> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")));
        let socket = config.map(|c| Self::Unix(c.join("trukari").join("tracking.sock")));
        socket.into_iter().chain([Self::Tcp(PORT)]).collect()
    }

    async fn connect(&self) -> io::Result<Box<dyn Stream>> {
        match self {
            #[cfg(windows)]
            Self::Pipe(name) => Ok(Box::new(tokio::net::windows::named_pipe::ClientOptions::new().open(name)?)),
            #[cfg(unix)]
            Self::Unix(path) => Ok(Box::new(tokio::net::UnixStream::connect(path).await?)),
            Self::Tcp(port) => {
                let stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, *port)).await?;
                stream.set_nodelay(true)?;
                Ok(Box::new(stream))
            }
        }
    }
}

#[derive(Debug)]
enum End {
    /// The plugin is stopping.
    Stopped,
    /// The daemon went away; normal when it restarts.
    Lost,
    Protocol(Bad),
}

impl From<Bad> for End {
    fn from(bad: Bad) -> Self {
        Self::Protocol(bad)
    }
}

async fn write(out: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> Result<(), End> {
    let write = async {
        out.write_all(bytes).await?;
        out.flush().await
    };
    match timeout(WRITE, write).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(End::Lost),
    }
}

fn limits(ceiling_kmh: f64, car_ceiling_kmh: f64, grace_s: f64) -> Option<Limits> {
    let speed = 1.0..=300.0;
    (speed.contains(&ceiling_kmh) && speed.contains(&car_ceiling_kmh) && (0.0..=600.0).contains(&grace_s))
        .then(|| Limits::new(ceiling_kmh / 3.6, car_ceiling_kmh / 3.6, grace_s))
}

struct Worker {
    shared: Arc<Shared>,
    meta: SessionMeta,
    addresses: Vec<Address>,
    incoming: mpsc::Receiver<(u64, Record)>,
    /// Not confirmed yet, oldest first.
    records: VecDeque<(u64, Record)>,
    seq: u64,
    /// Logged already, so a problem that stays is not repeated every 2 s.
    last_problem: Option<Bad>,
}

impl Worker {
    fn stopped(&self) -> bool {
        self.shared.stop.load(Ordering::Acquire)
    }

    /// Connects, and again after a pause whenever the connection ends.
    async fn run(&mut self) {
        while !self.stopped() {
            if let Some(stream) = self.connect().await {
                let shared = Arc::clone(&self.shared);
                let cut_off = async {
                    shared.stopping.notified().await;
                    sleep(GOODBYE).await;
                };
                let end = tokio::select! {
                    end = self.session(stream) => end,
                    () = cut_off => End::Stopped,
                };
                match end {
                    End::Stopped => return,
                    End::Protocol(bad) if self.last_problem != Some(bad) => {
                        self.last_problem = Some(bad);
                        self.shared.log.put(format!("Trukari connection closed: {bad:?}"));
                    }
                    End::Protocol(_) | End::Lost => {}
                }
            }
            self.collect();
            let again = tokio::time::Instant::now().checked_add(RECONNECT);
            let mut pause = pin!(sleep_until(again.unwrap_or_else(tokio::time::Instant::now)));
            while !self.stopped() {
                tokio::select! {
                    () = &mut pause => break,
                    () = self.shared.wake.notified() => self.collect(),
                }
            }
        }
    }

    async fn connect(&self) -> Option<Box<dyn Stream>> {
        for address in &self.addresses {
            if let Ok(Ok(stream)) = timeout(CONNECT, address.connect()).await {
                return Some(stream);
            }
        }
        None
    }

    /// Moves new records from the game thread into the list.
    fn collect(&mut self) {
        while let Ok(record) = self.incoming.try_recv() {
            if self.records.len() >= MAX_RECORDS {
                self.records.pop_front();
            }
            self.records.push_back(record);
        }
    }

    fn state(&mut self) -> Vec<u8> {
        let (mut snapshot, at) = *self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner);
        // Events travel as records.
        snapshot.events = crate::events::EventLog::EMPTY;
        let env = Envelope {
            seq: self.seq,
            ts_ms: unix_ms(),
            age_ms: u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX),
            alive: !self.stopped(),
        };
        self.seq = self.seq.wrapping_add(1);
        let state = snapshot::encode(&snapshot, &self.meta, env);
        [br#"{"type":"state","state":"#, state.as_slice(), b"}"].concat()
    }

    /// One connection, until it ends.
    async fn session(&mut self, stream: Box<dyn Stream>) -> End {
        match self.talk(stream).await {
            Ok(()) => End::Stopped,
            Err(end) => end,
        }
    }

    async fn talk(&mut self, stream: Box<dyn Stream>) -> Result<(), End> {
        let (mut input, mut out) = tokio::io::split(stream);
        let mut buf = Vec::with_capacity(1024);

        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(|_| Bad::Key)?;
        let (handshake, hello) = Handshake::start(secret)?;
        write(&mut out, &hello).await?;
        let answer = async {
            loop {
                if let Some(frame) = next_frame(&mut buf)? {
                    return Ok(frame);
                }
                if !matches!(input.read_buf(&mut buf).await, Ok(n) if n > 0) {
                    return Err(End::Lost);
                }
            }
        };
        let (kind, body) = timeout(HELLO, answer).await.map_err(|_| End::Lost)??;
        let (mut rx, mut tx) = handshake.finish(kind, &body)?;
        let session = SessionMessage {
            kind: "session",
            sid: self.meta.sid,
            game: self.meta.game,
            game_ver: &self.meta.game_ver,
            plugin_ver: env!("CARGO_PKG_VERSION"),
        };
        write(&mut out, &tx.seal(&serde_json::to_vec(&session).map_err(|_| Bad::Frame)?)?).await?;
        self.last_problem = None;
        self.shared.log.put("connected to Trukari".to_owned());

        // Everything not confirmed yet is sent again on a new connection.
        let mut sent = 0;
        let mut ticker = tokio::time::interval(STATE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                () = self.shared.wake.notified() => {}
                // Cancel safe: bytes already read are in `buf`.
                read = input.read_buf(&mut buf) => {
                    if !matches!(read, Ok(n) if n > 0) {
                        return Err(End::Lost);
                    }
                    while let Some((kind, body)) = next_frame(&mut buf)? {
                        let payload = rx.open(kind, &body)?;
                        self.handle(payload, sent);
                    }
                    continue;
                }
            }
            self.collect();
            for (rec, record) in self.records.iter().filter(|(rec, _)| *rec > sent) {
                let kind = match record {
                    Record::Event { .. } => "event",
                    Record::Job { .. } => "job",
                    Record::Bus { .. } => "bus",
                };
                let json = serde_json::to_vec(&RecordMessage { kind, rec: *rec, record }).map_err(|_| Bad::Frame)?;
                write(&mut out, &tx.seal(&json)?).await?;
            }
            sent = self.records.back().map_or(sent, |(rec, _)| *rec);
            let state = self.state();
            write(&mut out, &tx.seal(&state)?).await?;
            if self.stopped() {
                write(&mut out, &tx.seal(br#"{"type":"bye"}"#)?).await?;
                let _ = out.shutdown().await;
                return Ok(());
            }
        }
    }

    /// A signed message from the daemon. Unknown or invalid content is
    /// ignored.
    fn handle(&mut self, payload: &[u8], sent: u64) {
        match serde_json::from_slice(payload) {
            Ok(FromDaemon::Settings { ceiling_kmh, car_ceiling_kmh, grace_s }) => {
                if let Some(limits) = limits(ceiling_kmh, car_ceiling_kmh, grace_s) {
                    self.shared.limits.put(limits);
                }
            }
            // Never more than was sent on this connection.
            Ok(FromDaemon::Ack { rec }) => self.records.retain(|(r, _)| *r > rec.min(sent)),
            Ok(FromDaemon::Unknown) | Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests;
