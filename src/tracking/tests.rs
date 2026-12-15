use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use serde_json::{Value, json};

use super::protocol::{Receiver, Sender, next_frame, test_daemon};
use super::*;
use crate::events::{Cancelled, EventKind, EventLog};
use crate::snapshot::{BusStop, Caps, FixedStr, MAX_STOPS};

fn meta() -> SessionMeta {
    SessionMeta { sid: 7, game: "ets2", game_ver: "1.22".to_owned() }
}

fn event(link: &mut Link, log: &mut EventLog) {
    let event = log.push(EventKind::JobCancelled(Cancelled { penalty: Some(5) }), 1, None);
    link.record(Record::Event { event });
}

struct Daemon {
    stream: TcpStream,
    buf: Vec<u8>,
    rx: Receiver,
    tx: Sender,
}

impl Daemon {
    fn accept(listener: &TcpListener) -> Self {
        let mut stream = listener.accept().unwrap().0;
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // Client hello: 4 bytes length, 1 byte type, 44 bytes body.
        let mut hello = [0; 49];
        stream.read_exact(&mut hello).unwrap();
        let (reply, rx, tx) = test_daemon::accept(&hello[5..], [3; 32]);
        stream.write_all(&reply).unwrap();
        let mut d = Self { stream, buf: Vec::new(), rx, tx };
        let first = d.receive();
        assert_eq!((&first["type"], &first["sid"], &first["game"]), (&json!("session"), &json!(7), &json!("ets2")));
        d
    }

    fn receive(&mut self) -> Value {
        loop {
            if let Some((kind, body)) = next_frame(&mut self.buf).unwrap() {
                return serde_json::from_slice(self.rx.open(kind, &body).unwrap()).unwrap();
            }
            let mut chunk = [0; 4096];
            let n = self.stream.read(&mut chunk).unwrap();
            assert!(n > 0, "plugin closed the connection");
            self.buf.extend(&chunk[..n]);
        }
    }

    /// The next message of this type.
    fn wait_for(&mut self, kind: &str) -> Value {
        loop {
            let m = self.receive();
            if m["type"] == kind {
                return m;
            }
        }
    }

    fn send(&mut self, m: &Value) {
        let bytes = self.tx.seal(m.to_string().as_bytes()).unwrap();
        self.stream.write_all(&bytes).unwrap();
    }
}

fn started() -> (TcpListener, Link) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let link = start_at(meta(), Snapshot::new(Caps::default()), vec![Address::Tcp(port)]).unwrap();
    (listener, link)
}

/// Runs `take` until it has a value, like the game does on every frame.
fn poll<T>(take: impl Fn() -> Option<T>) -> T {
    for _ in 0..500 {
        if let Some(v) = take() {
            return v;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("nothing arrived");
}

#[test]
fn unconfirmed_records_come_again_after_a_reconnect() {
    let (listener, mut link) = started();
    let mut log = EventLog::EMPTY;
    // Before the daemon is there.
    event(&mut link, &mut log);
    let mut d = Daemon::accept(&listener);
    event(&mut link, &mut log);
    assert_eq!(d.wait_for("event")["rec"], 1);
    let second = d.wait_for("event");
    assert_eq!((&second["rec"], &second["event"]["id"], &second["event"]["penalty"]), (&json!(2), &json!(2), &json!(5)));
    // An `ack` for something never sent must not delete later records.
    d.send(&json!({"type": "ack", "rec": 1}));
    let state = d.wait_for("state");
    assert_eq!((&state["state"]["schema"], &state["state"]["events"]), (&json!(crate::snapshot::SCHEMA), &json!([])));
    d.wait_for("state");
    drop(d);

    link.record(Record::Job { job: None });
    let mut d = Daemon::accept(&listener);
    assert_eq!(d.wait_for("event")["rec"], 2);
    let job = d.wait_for("job");
    assert_eq!((&job["rec"], &job["job"]), (&json!(3), &Value::Null));
    d.send(&json!({"type": "ack", "rec": u64::MAX}));
    d.wait_for("state");
    d.wait_for("state");
    event(&mut link, &mut log);
    assert_eq!(d.wait_for("event")["rec"], 4);
    assert!(link.shutdown());
    d.wait_for("bye");
}

#[test]
fn settings_are_checked_and_reach_the_game_thread() {
    let (listener, link) = started();
    let mut d = Daemon::accept(&listener);
    assert_eq!(poll(|| link.take_log()), "connected to Trukari");
    for bad in [
        json!({"type": "settings", "ceiling_kmh": 0.0, "car_ceiling_kmh": 90.0, "grace_s": 1.0}),
        json!({"type": "settings", "ceiling_kmh": "fast"}),
        json!({"type": "from_the_future", "x": [1, 2]}),
        json!(42),
    ] {
        d.send(&bad);
    }
    d.send(&json!({"type": "settings", "ceiling_kmh": 90.0, "car_ceiling_kmh": 108.0, "grace_s": 5.0}));
    assert_eq!(poll(|| link.take_limits()), Limits::new(25.0, 30.0, 5.0));
    assert!(link.take_limits().is_none());
    assert!(link.shutdown());
}

#[test]
fn forged_daemon_message_closes_and_the_plugin_connects_again() {
    let (listener, link) = started();
    let mut d = Daemon::accept(&listener);
    let mut bytes = d.tx.seal(br#"{"type":"ack","rec":1}"#).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    d.stream.write_all(&bytes).unwrap();
    poll(|| link.take_log().filter(|l| l.contains("Signature")));
    Daemon::accept(&listener).wait_for("state");
    assert!(link.shutdown());
}

/// A daemon that accepts and then hangs must not hold up the game: not while
/// it runs (the queue overflows) and not when it closes.
#[test]
fn hanging_daemon_never_blocks_the_game_thread_or_the_shutdown() {
    let (listener, mut link) = started();
    let d = Daemon::accept(&listener);
    let mut log = EventLog::EMPTY;
    let started = Instant::now();
    let mut slowest = Duration::ZERO;
    for _ in 0..200_000 {
        let call = Instant::now();
        event(&mut link, &mut log);
        slowest = slowest.max(call.elapsed());
        if started.elapsed() > Duration::from_secs(1) {
            break;
        }
    }
    assert!(slowest < Duration::from_millis(100), "{slowest:?}");
    let closing = Instant::now();
    assert!(link.shutdown(), "thread still running");
    assert!(closing.elapsed() < SHUTDOWN_GRACE);
    drop(d);
}

#[test]
fn stops_quickly_without_a_daemon() {
    let link = start_at(meta(), Snapshot::new(Caps::default()), vec![Address::Tcp(1)]).unwrap();
    thread::sleep(Duration::from_millis(50));
    assert!(link.shutdown());
}

#[test]
fn largest_coach_route_fits_a_frame() {
    // Control characters need six bytes each in JSON.
    let stop = BusStop {
        src: FixedStr::from_str_trunc(&"\u{1}".repeat(64)),
        src_id: FixedStr::from_str_trunc(&"\u{1}".repeat(48)),
        dst: FixedStr::from_str_trunc(&"\u{1}".repeat(64)),
        dst_id: FixedStr::from_str_trunc(&"\u{1}".repeat(48)),
        departure_min: Some(u32::MAX),
        departed_min: Some(u32::MAX),
        arrival_min: Some(u32::MAX),
        arrived_min: Some(u32::MAX),
        passengers_in: Some(u32::MAX),
        passengers_out: Some(u32::MAX),
    };
    let stops = vec![stop; usize::try_from(MAX_STOPS).unwrap()];
    let record = Record::Bus { bus: Some(BusRoute { stages: u32::MAX, stops, ..BusRoute::default() }) };
    let json = serde_json::to_vec(&RecordMessage { kind: "bus", rec: u64::MAX, record: &record }).unwrap();
    assert!(json.len() < 65_000, "{}", json.len());
    let back: Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(back["bus"]["stops"].as_array().unwrap().len(), 32);
}
