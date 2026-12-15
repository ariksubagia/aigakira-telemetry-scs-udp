#![forbid(unsafe_code)]
//! SDK gameplay events (job delivered, fine, ferry, ...) as plain data.
//!
//! UDP may lose a datagram, so every event is repeated in all datagrams of
//! the next [`REPEAT`]. Receivers drop repeats by `id`, which counts up from
//! 1 within one `sid`; a gap in the ids means an event was missed.

use std::time::{Duration, Instant};

use serde::{Serialize, Serializer};

use crate::snapshot::{FixedStr, num};

pub const REPEAT: Duration = Duration::from_secs(5);
/// Events remembered at once; the game sends them one at a time.
const SLOTS: usize = 8;

fn frac<S: Serializer>(v: &Option<f32>, s: S) -> Result<S::Ok, S::Error> {
    v.map(|v| num(v, 4)).serialize(s)
}

fn tenth<S: Serializer>(v: &Option<f32>, s: S) -> Result<S::Ok, S::Error> {
    v.map(|v| num(v, 1)).serialize(s)
}

/// `job.delivered`, `car_job.delivered` and `bus_job.completed`. A value the
/// game did not send is left out instead of guessed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Finished {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revenue: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xp: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "tenth")]
    pub distance_km: Option<f32>,
    /// Time spent on the job, in in-game minutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_min: Option<u32>,
    /// 0..1
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "frac")]
    pub cargo_damage: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "frac")]
    pub vehicle_damage: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "frac")]
    pub satisfaction: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_park: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_load: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Cancelled {
    pub penalty: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Crossing {
    pub amount: Option<i64>,
    pub src: FixedStr<64>,
    pub src_id: FixedStr<48>,
    pub dst: FixedStr<64>,
    pub dst_id: FixedStr<48>,
}

/// `type` on the wire is the SDK event id.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum EventKind {
    #[serde(rename = "job.delivered")]
    JobDelivered(Finished),
    #[serde(rename = "job.cancelled")]
    JobCancelled(Cancelled),
    #[serde(rename = "car_job.delivered")]
    CarJobDelivered(Finished),
    #[serde(rename = "car_job.cancelled")]
    CarJobCancelled(Cancelled),
    #[serde(rename = "bus_job.completed")]
    BusJobCompleted(Finished),
    #[serde(rename = "bus_job.cancelled")]
    BusJobCancelled(Cancelled),
    /// The offence stays text, so one added by a game update is not lost.
    #[serde(rename = "player.fined")]
    Fined { offence: FixedStr<48>, amount: Option<i64> },
    #[serde(rename = "player.tollgate.paid")]
    Tollgate { amount: Option<i64> },
    #[serde(rename = "player.use.ferry")]
    Ferry(Crossing),
    #[serde(rename = "player.use.train")]
    Train(Crossing),
    /// An event this version does not know.
    #[serde(rename = "other")]
    Other { name: FixedStr<48> },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct GameEvent {
    pub id: u32,
    /// Unix time in ms when the game reported it.
    pub ts: u64,
    pub game_time_min: Option<u32>,
    #[serde(skip)]
    pub at: Instant,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// The last few events; `Copy`, so it travels with the snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EventLog {
    slots: [Option<GameEvent>; SLOTS],
    last_id: u32,
}

impl EventLog {
    pub const EMPTY: Self = Self { slots: [None; SLOTS], last_id: 0 };

    pub fn push(&mut self, kind: EventKind, ts: u64, game_time_min: Option<u32>) -> GameEvent {
        self.last_id = self.last_id.wrapping_add(1);
        let event = GameEvent { id: self.last_id, ts, game_time_min, at: Instant::now(), kind };
        self.slots.rotate_left(1);
        if let Some(last) = self.slots.last_mut() {
            *last = Some(event);
        }
        event
    }

    pub const fn last_id(&self) -> u32 {
        self.last_id
    }

    /// Events still being repeated, oldest first.
    pub fn fresh(&self) -> impl Iterator<Item = &GameEvent> {
        self.slots.iter().flatten().filter(|e| e.at.elapsed() < REPEAT)
    }

    /// Picks the events that fit into `budget` bytes. When not all fit, the
    /// start rotates with `seq`, so each one gets its turn.
    pub fn fitting(&self, budget: usize, seq: u64) -> Vec<&GameEvent> {
        let mut fresh: Vec<&GameEvent> = self.fresh().collect();
        let Ok(len) = u64::try_from(fresh.len()) else { return Vec::new() };
        let start = usize::try_from(seq.checked_rem(len).unwrap_or(0)).unwrap_or(0);
        fresh.rotate_left(start);
        let mut left = budget;
        fresh.retain(|e| {
            // +1 for the comma.
            let size = serde_json::to_vec(e).map_or(usize::MAX, |b| b.len().saturating_add(1));
            match left.checked_sub(size) {
                Some(rest) => {
                    left = rest;
                    true
                }
                None => false,
            }
        });
        fresh.sort_by_key(|e| e.id);
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn wire(kind: EventKind) -> Value {
        let mut log = EventLog::EMPTY;
        log.push(kind, 1_000, Some(60));
        serde_json::to_value(log.fresh().next().unwrap()).unwrap()
    }

    #[test]
    fn every_event_type_has_its_sdk_name_and_values() {
        let done = Finished {
            revenue: Some(15_420),
            xp: Some(812),
            distance_km: Some(1_050.44),
            time_min: Some(930),
            cargo_damage: Some(0.0213),
            auto_park: Some(false),
            auto_load: Some(true),
            ..Finished::default()
        };
        assert_eq!(
            wire(EventKind::JobDelivered(done)),
            json!({"id":1,"ts":1000,"game_time_min":60,"type":"job.delivered","revenue":15420,"xp":812,
                   "distance_km":1050.4_f32,"time_min":930,"cargo_damage":0.0213_f32,"auto_park":false,"auto_load":true})
        );
        let bus = Finished { satisfaction: Some(0.93), ..Finished::default() };
        let v = wire(EventKind::BusJobCompleted(bus));
        assert_eq!(v["type"], "bus_job.completed");
        assert!(v.get("satisfaction").is_some() && v.get("cargo_damage").is_none());

        let fine = EventKind::Fined { offence: FixedStr::from_str_trunc("speeding_camera"), amount: Some(550) };
        assert_eq!(
            wire(fine),
            json!({"id":1,"ts":1000,"game_time_min":60,"type":"player.fined","offence":"speeding_camera","amount":550})
        );
        let ferry = Crossing {
            amount: Some(402),
            src: FixedStr::from_str_trunc("Göteborg"),
            src_id: FixedStr::from_str_trunc("goteborg"),
            dst: FixedStr::from_str_trunc("Kiel"),
            dst_id: FixedStr::from_str_trunc("kiel"),
        };
        let v = wire(EventKind::Ferry(ferry));
        assert_eq!((&v["type"], &v["src"], &v["dst_id"]), (&json!("player.use.ferry"), &json!("Göteborg"), &json!("kiel")));
        for (kind, name) in [
            (EventKind::JobCancelled(Cancelled { penalty: Some(1) }), "job.cancelled"),
            (EventKind::CarJobDelivered(Finished::default()), "car_job.delivered"),
            (EventKind::CarJobCancelled(Cancelled::default()), "car_job.cancelled"),
            (EventKind::BusJobCancelled(Cancelled::default()), "bus_job.cancelled"),
            (EventKind::Tollgate { amount: Some(12) }, "player.tollgate.paid"),
            (EventKind::Train(ferry), "player.use.train"),
            (EventKind::Other { name: FixedStr::from_str_trunc("new.event") }, "other"),
        ] {
            assert_eq!(wire(kind)["type"], name);
        }
    }

    #[test]
    fn log_keeps_the_newest_and_expires_old_events() {
        let mut log = EventLog::EMPTY;
        for i in 0..10 {
            log.push(EventKind::Tollgate { amount: Some(i) }, i as u64, None);
        }
        let ids: Vec<u32> = log.fresh().map(|e| e.id).collect();
        assert_eq!(ids, (3..=10).collect::<Vec<_>>());
        for e in log.slots.iter_mut().flatten() {
            e.at = Instant::now().checked_sub(REPEAT).unwrap();
        }
        assert_eq!(log.fresh().count(), 0);
        assert_eq!(log.last_id(), 10);
    }

    #[test]
    fn a_small_budget_still_sends_every_event_in_turn() {
        let mut log = EventLog::EMPTY;
        for i in 0..4 {
            log.push(EventKind::Tollgate { amount: Some(i) }, 0, None);
        }
        let one = serde_json::to_vec(log.fresh().next().unwrap()).unwrap().len() + 1;
        let mut seen = std::collections::BTreeSet::new();
        for seq in 0..4 {
            let picked = log.fitting(one, seq);
            assert_eq!(picked.len(), 1);
            seen.extend(picked.iter().map(|e| e.id));
        }
        assert_eq!(seen.len(), 4);
        let order: Vec<u32> = log.fitting(4 * one, 2).iter().map(|e| e.id).collect();
        assert_eq!(order, [1, 2, 3, 4], "oldest first, also within one millisecond");
        assert!(log.fitting(0, 0).is_empty());
        assert!(EventLog::EMPTY.fitting(1_000, 7).is_empty());
    }
}
