#![forbid(unsafe_code)]
//! Plain-data telemetry snapshot (written on the game thread) and its compact
//! JSON wire encoding (performed on the UDP worker thread).
//!
//! Channel names, types and units, verified against `scs-sdk` 0.1.1
//! `channels::truck` and the raw `scs-sdk-sys` header constants:
//!
//! | field                 | SDK channel                          | type | unit / meaning              |
//! |-----------------------|--------------------------------------|------|-----------------------------|
//! | speed_ms              | truck.speed                          | f32  | m/s, negative = reverse     |
//! | engine_rpm            | truck.engine.rpm                     | f32  | rpm                         |
//! | engine_gear           | truck.engine.gear                    | i32  | >0 fwd, 0 N, <0 reverse     |
//! | displayed_gear        | truck.displayed.gear (ETS2 1.11+)    | i32  | dashboard gear              |
//! | input_*               | truck.input.{steering,throttle,brake,clutch}     | f32 | steer <-1;1>, others <0;1> |
//! | effective_*           | truck.effective.{steering,throttle,brake,clutch} | f32 | as used by simulation      |
//! | cruise_ms             | truck.cruise_control                 | f32  | m/s, 0 = cruise disabled    |
//! | parking_brake         | truck.brake.parking                  | bool |                             |
//! | motor_brake           | truck.brake.motor                    | bool | engine brake                |
//! | retarder_level        | truck.brake.retarder                 | u32  | 0..=retarder.steps          |
//! | fuel_l                | truck.fuel.amount                    | f32  | litres                      |
//! | fuel_warning          | truck.fuel.warning                   | bool |                             |
//! | fuel_avg_l_per_km     | truck.fuel.consumption.average       | f32  | l/km                        |
//! | fuel_range_km         | truck.fuel.range (ETS2 1.12+)        | f32  | km                          |
//! | lblinker / rblinker   | truck.lblinker / truck.rblinker      | bool | logical switch state        |
//! | hazard                | truck.hazard.warning (ETS2 1.17+)    | bool | logical switch state        |
//! | l/rblinker_lamp       | truck.light.lblinker / .rblinker (ETS2 1.04+) | bool | lamp currently lit |
//! | light_*               | truck.light.{parking,beam.low,beam.high,beacon,brake,reverse} | bool |  |
//! | light_aux_front/roof  | truck.light.aux.front / .roof        | u32  | 0 off, 1 dimmed, 2 full     |
//! | engine_on             | truck.engine.enabled                 | bool |                             |
//! | electric_on           | truck.electric.enabled               | bool |                             |
//! | wipers                | truck.wipers                         | bool |                             |
//! | diff_lock             | truck.differential_lock (ETS2 1.17+) | bool |                             |
//! | lift_axle             | truck.lift_axle (ETS2 1.17+, ATS 1.04+) | bool | control set to lifted        |
//! | lift_axle_indicator   | truck.lift_axle.indicator            | bool | indicator lamp lit          |
//! | trailer_lift_axle     | truck.trailer.lift_axle              | bool | control set to lifted        |
//! | trailer_lift_axle_indicator | truck.trailer.lift_axle.indicator | bool | indicator lamp lit       |
//! | warn_air              | truck.brake.air.pressure.warning     | bool |                             |
//! | warn_air_emergency    | truck.brake.air.pressure.emergency (ETS2 1.01+) | bool |                  |
//! | warn_oil              | truck.oil.pressure.warning           | bool |                             |
//! | warn_water            | truck.water.temperature.warning      | bool |                             |
//! | warn_battery          | truck.battery.voltage.warning        | bool |                             |
//! | warn_adblue           | truck.adblue.warning (ETS2-only 1.12+) | bool |                           |
//! | nav_speed_limit_ms    | truck.navigation.speed.limit (ETS2 1.12+) | f32 | m/s, 0 = no limit known |
//! | navigation_distance_m | truck.navigation.distance (ETS2 1.12+, ATS 1.00+) | f32 | meters to navigation target |
//! | navigation_time_s    | truck.navigation.time (ETS2 1.12+, ATS 1.00+) | f32 | advisor ETA in simulated seconds |
//! | local_scale          | common.local.scale (when provided) | f32 | simulated seconds per real second; defaults to 1 |
//! | rest_stop_min        | common.rest.stop (ETS2 1.09+, ATS 1.00+) | i32 | in-game minutes until next rest stop |
//! | mandatory_break_min  | mandatory.break (ETS2 1.21+, ATS 1.08+) | i32 | in-game minutes until the mandatory break |
//! | mp_offset_min        | multiplayer.time.offset (ETS2 1.18+, ATS 1.05+) | i32 | Convoy time offset, 0 = none |
//! | bus.satisfaction     | bus_job.average_satisfaction (ETS2 1.20+) | f32 | <0;1>, only during a bus job |
//! | game_time_min        | common.game.time (ETS2 1.09+, ATS 1.00+) | u32 | in-game minutes since first day |
//! | world_pos / heading  | truck.world.placement                | DPlacement | world (x, y, z) m & orientation |
//!
//! Truck configuration attributes (configuration id `truck`):
//! `fuel.capacity` f32, `retarder.steps` u32, `gears.forward` u32,
//! `gears.reverse` u32, `rpm.limit` f32.
//!
//! Job configuration attributes (configuration id `job`, ETS2 1.09+, ATS 1.00+):
//! `source.city`, `source.city.id`, `source.company`, `source.company.id`,
//! `destination.city`, `destination.city.id`, `destination.company`, `destination.company.id`,
//! `cargo`, `cargo.id`, `cargo.mass`, `cargo.unit.mass`, `cargo.unit.count`,
//! `cargo.loaded`, `income`, `delivery.time`, `planned_distance.km`, `job.market`, `is.special.job`.

use serde::{Serialize, Serializer};

use crate::events::{EventLog, GameEvent};
use crate::overspeed::Overspeed;

/// Wire schema identifier. Receivers compare it exactly, so it changes only
/// when a field is removed or changes its meaning.
pub const SCHEMA: &str = "aigakira.scs.telemetry/1";
/// Goes up when fields are added. 1 (or missing) = before gameplay events.
pub const SCHEMA_REV: u32 = 3;
/// Hard ceiling for one datagram: the smallest receive buffer in use (map and
/// overlay). Events that do not fit wait for the next datagram.
pub const MAX_DATAGRAM: usize = 4096;

/// Copy-able fixed-capacity UTF-8 string so `Snapshot` stays `Copy` and the
/// game thread never allocates when publishing frames.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FixedStr<const N: usize> {
    buf: [u8; N],
    len: u8,
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<const N: usize> std::fmt::Debug for FixedStr<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("FixedStr").field(&self.as_str()).finish()
    }
}

impl<const N: usize> FixedStr<N> {
    pub const EMPTY: Self = Self { buf: [0; N], len: 0 };

    pub fn from_str_trunc(s: &str) -> Self {
        let max = N.min(u8::MAX as usize);
        let mut end = s.len().min(max);
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut buf = [0u8; N];
        if let (Some(dst), Some(src)) = (buf.get_mut(..end), s.as_bytes().get(..end)) {
            dst.copy_from_slice(src);
        }
        Self { buf, len: u8::try_from(end).unwrap_or(0) }
    }

    pub fn as_str(&self) -> &str {
        self.buf.get(..usize::from(self.len)).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("")
    }
}

impl<const N: usize> Serialize for FixedStr<N> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// Which SDK configuration the job came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    /// `job`: trucks.
    #[default]
    Freight,
    /// `car_job`: courier and car delivery (ATS).
    Car,
}

/// Active bus job (`bus_job` configuration, ETS2): the job and its current
/// stage. Times are absolute in-game minutes like `game_time_min`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct BusJob {
    pub stages: u32,
    /// Zero-based.
    pub stage: u32,
    pub market: FixedStr<32>,
    pub income: Option<u64>,
    pub planned_km: Option<u32>,
    pub src: FixedStr<64>,
    pub src_id: FixedStr<48>,
    pub dst: FixedStr<64>,
    pub dst_id: FixedStr<48>,
    pub departure_min: Option<u32>,
    pub departed_min: Option<u32>,
    pub arrival_min: Option<u32>,
    pub arrived_min: Option<u32>,
    pub passengers_in: Option<u32>,
    pub passengers_out: Option<u32>,
    /// Planned and actual arrival of the stage before this one, which the game
    /// may only report once the next stage is current.
    pub prev_arrival_min: Option<u32>,
    pub prev_arrived_min: Option<u32>,
}

/// Stops of a coach job sent at most.
pub const MAX_STOPS: u32 = 32;

/// Coach job with all its stops, for the tracking channel.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct BusRoute {
    pub stages: u32,
    pub stage: u32,
    pub market: FixedStr<32>,
    pub income: Option<u64>,
    pub planned_km: Option<u32>,
    pub stops: Vec<BusStop>,
}

/// One stage of a coach job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct BusStop {
    pub src: FixedStr<64>,
    pub src_id: FixedStr<48>,
    pub dst: FixedStr<64>,
    pub dst_id: FixedStr<48>,
    pub departure_min: Option<u32>,
    pub departed_min: Option<u32>,
    pub arrival_min: Option<u32>,
    pub arrived_min: Option<u32>,
    pub passengers_in: Option<u32>,
    pub passengers_out: Option<u32>,
}

/// Job and what its customer cares about (ATS car jobs), for the tracking
/// channel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JobRecord {
    pub job: JobInfo,
    pub prio_cargo: Option<bool>,
    pub prio_time: Option<bool>,
    pub prio_vehicle: Option<bool>,
}

impl Serialize for JobRecord {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(flatten)]
            job: JobWire<'a>,
            prio_cargo: Option<bool>,
            prio_time: Option<bool>,
            prio_vehicle: Option<bool>,
        }
        Wire {
            job: JobWire::from(&self.job),
            prio_cargo: self.prio_cargo,
            prio_time: self.prio_time,
            prio_vehicle: self.prio_vehicle,
        }
        .serialize(s)
    }
}

/// Active job metadata from the `job` or `car_job` configuration event.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JobInfo {
    pub kind: JobKind,
    pub src_city: FixedStr<64>,
    pub src_city_id: FixedStr<48>,
    pub src_company: FixedStr<64>,
    pub src_company_id: FixedStr<48>,
    pub dst_city: FixedStr<64>,
    pub dst_city_id: FixedStr<48>,
    pub dst_company: FixedStr<64>,
    pub dst_company_id: FixedStr<48>,
    pub cargo: FixedStr<64>,
    pub cargo_id: FixedStr<48>,
    pub cargo_mass_kg: f32,
    pub cargo_unit_mass_kg: f32,
    pub cargo_unit_count: u32,
    pub cargo_loaded: bool,
    pub income: u64,
    pub delivery_min: u32,
    pub planned_km: u32,
    pub market: FixedStr<32>,
    pub special: bool,
}

/// Which version-gated channels the running game schema provides.
/// Unavailable channels are emitted as JSON `null` rather than a fake value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    pub displayed_gear: bool,
    pub hazard: bool,
    pub blinker_lamps: bool,
    pub fuel_range: bool,
    pub adblue: bool,
    pub air_emergency: bool,
    pub diff_lock: bool,
    pub lift_axle: bool,
    pub navigation: bool,
    pub navigation_distance: bool,
    pub navigation_time: bool,
    pub rest_stop: bool,
    pub game_time: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot {
    pub caps: Caps,
    /// SDK pause state. The SDK starts paused and sends `started` once the
    /// simulation runs; main menu, ESC menu and loading are all "paused".
    pub paused: bool,
    /// A non-empty `truck` configuration has been received (player has a truck).
    pub truck_present: bool,

    // truck configuration
    pub fuel_capacity_l: f32,
    pub retarder_steps: u32,
    pub forward_gears: u32,
    pub reverse_gears: u32,
    pub rpm_limit: f32,

    // driving
    pub speed_ms: f32,
    pub engine_rpm: f32,
    pub engine_gear: i32,
    pub displayed_gear: i32,
    pub input_steering: f32,
    pub input_throttle: f32,
    pub input_brake: f32,
    pub input_clutch: f32,
    pub effective_steering: f32,
    pub effective_throttle: f32,
    pub effective_brake: f32,
    pub effective_clutch: f32,

    // fuel
    pub fuel_l: f32,
    pub fuel_warning: bool,
    pub fuel_avg_l_per_km: f32,
    pub fuel_range_km: f32,

    // cruise / brakes
    pub cruise_ms: f32,
    pub parking_brake: bool,
    pub motor_brake: bool,
    pub retarder_level: u32,

    // indicators
    pub lblinker: bool,
    pub rblinker: bool,
    pub hazard: bool,
    pub lblinker_lamp: bool,
    pub rblinker_lamp: bool,
    pub engine_on: bool,
    pub electric_on: bool,
    pub wipers: bool,
    pub diff_lock: bool,
    /// Lift axle control is set to lifted (the SDK value; `axle.*_active` is the opposite).
    pub lift_axle: bool,
    pub lift_axle_indicator: bool,
    pub trailer_lift_axle: bool,
    pub trailer_lift_axle_indicator: bool,

    // lights
    pub light_parking: bool,
    pub light_low_beam: bool,
    pub light_high_beam: bool,
    pub light_beacon: bool,
    pub light_brake: bool,
    pub light_reverse: bool,
    pub light_aux_front: u32,
    pub light_aux_roof: u32,

    // warnings
    pub warn_air: bool,
    pub warn_air_emergency: bool,
    pub warn_oil: bool,
    pub warn_water: bool,
    pub warn_battery: bool,
    pub warn_adblue: bool,

    // navigation
    pub nav_speed_limit_ms: f32,
    pub navigation_distance_m: f32,
    pub navigation_time_s: f32,
    pub local_scale: f32,
    /// `None` while the game provides no value (e.g. fatigue switched off).
    pub rest_stop_min: Option<i32>,
    pub mandatory_break_min: Option<i32>,
    pub mp_offset_min: Option<i32>,
    pub game_time_min: u32,

    // world placement
    pub pos_x: f64,
    pub pos_y: f64,
    pub pos_z: f64,
    pub pos_heading: f32,
    pub pos_pitch: f32,
    pub pos_roll: f32,

    // active job (departure, destination, cargo)
    pub job_present: bool,
    pub job_rev: u32,
    pub job: JobInfo,
    pub bus: Option<BusJob>,
    pub bus_rev: u32,
    pub bus_satisfaction: Option<f32>,

    // tracking; not reset when the truck goes away
    pub over: Overspeed,
    pub events: EventLog,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self::new(Caps::default())
    }
}

impl Snapshot {
    pub const fn new(caps: Caps) -> Self {
        Self {
            caps,
            paused: true,
            truck_present: false,
            fuel_capacity_l: 0.0,
            retarder_steps: 0,
            forward_gears: 0,
            reverse_gears: 0,
            rpm_limit: 0.0,
            speed_ms: 0.0,
            engine_rpm: 0.0,
            engine_gear: 0,
            displayed_gear: 0,
            input_steering: 0.0,
            input_throttle: 0.0,
            input_brake: 0.0,
            input_clutch: 0.0,
            effective_steering: 0.0,
            effective_throttle: 0.0,
            effective_brake: 0.0,
            effective_clutch: 0.0,
            fuel_l: 0.0,
            fuel_warning: false,
            fuel_avg_l_per_km: 0.0,
            fuel_range_km: 0.0,
            cruise_ms: 0.0,
            parking_brake: false,
            motor_brake: false,
            retarder_level: 0,
            lblinker: false,
            rblinker: false,
            hazard: false,
            lblinker_lamp: false,
            rblinker_lamp: false,
            engine_on: false,
            electric_on: false,
            wipers: false,
            diff_lock: false,
            lift_axle: false,
            lift_axle_indicator: false,
            trailer_lift_axle: false,
            trailer_lift_axle_indicator: false,
            light_parking: false,
            light_low_beam: false,
            light_high_beam: false,
            light_beacon: false,
            light_brake: false,
            light_reverse: false,
            light_aux_front: 0,
            light_aux_roof: 0,
            warn_air: false,
            warn_air_emergency: false,
            warn_oil: false,
            warn_water: false,
            warn_battery: false,
            warn_adblue: false,
            nav_speed_limit_ms: 0.0,
            navigation_distance_m: 0.0,
            navigation_time_s: 0.0,
            local_scale: 1.0,
            rest_stop_min: None,
            mandatory_break_min: None,
            mp_offset_min: None,
            game_time_min: 0,
            pos_x: 0.0,
            pos_y: 0.0,
            pos_z: 0.0,
            pos_heading: 0.0,
            pos_pitch: 0.0,
            pos_roll: 0.0,
            job_present: false,
            job_rev: 0,
            bus: None,
            bus_rev: 0,
            bus_satisfaction: None,
            over: Overspeed::new(0.0, 0),
            events: EventLog::EMPTY,
            job: JobInfo {
                kind: JobKind::Freight,
                src_city: FixedStr::EMPTY,
                src_city_id: FixedStr::EMPTY,
                src_company: FixedStr::EMPTY,
                src_company_id: FixedStr::EMPTY,
                dst_city: FixedStr::EMPTY,
                dst_city_id: FixedStr::EMPTY,
                dst_company: FixedStr::EMPTY,
                dst_company_id: FixedStr::EMPTY,
                cargo: FixedStr::EMPTY,
                cargo_id: FixedStr::EMPTY,
                cargo_mass_kg: 0.0,
                cargo_unit_mass_kg: 0.0,
                cargo_unit_count: 0,
                cargo_loaded: false,
                income: 0,
                delivery_min: 0,
                planned_km: 0,
                market: FixedStr::EMPTY,
                special: false,
            },
        }
    }

    pub fn cruise_on(&self) -> bool {
        self.cruise_ms.is_finite() && self.cruise_ms > 0.01
    }

    /// The state a receiver should see. Without a truck (main menu, profile
    /// selection) the channel values are stale leftovers, so safe defaults are
    /// emitted instead. Internal state is kept intact because channels without
    /// `EACH_FRAME` are only re-sent by the SDK when they change.
    pub fn effective(&self) -> Self {
        if self.truck_present {
            *self
        } else {
            Self {
                paused: self.paused,
                over: self.over,
                events: self.events,
                ..Self::new(self.caps)
            }
        }
    }

    /// Low-cardinality state used to wake the UDP worker immediately on a
    /// discrete change (blinker toggle, cruise on/off, gear...), so button-like
    /// states reach the receiver without waiting for the next periodic tick.
    pub fn discrete(&self) -> Discrete {
        let flags = [
            self.paused,
            self.truck_present,
            self.cruise_on(),
            self.parking_brake,
            self.motor_brake,
            self.lblinker,
            self.rblinker,
            self.hazard,
            self.lblinker_lamp,
            self.rblinker_lamp,
            self.engine_on,
            self.electric_on,
            self.wipers,
            self.diff_lock,
            self.light_parking,
            self.light_low_beam,
            self.light_high_beam,
            self.light_beacon,
            self.light_brake,
            self.light_reverse,
            self.fuel_warning,
            self.warn_air,
            self.warn_air_emergency,
            self.warn_oil,
            self.warn_water,
            self.warn_battery,
            self.warn_adblue,
            self.job_present,
            self.lift_axle,
            self.lift_axle_indicator,
            self.trailer_lift_axle,
            self.trailer_lift_axle_indicator,
        ];
        let bits = flags
            .iter()
            .enumerate()
            .fold(0u64, |acc, (i, &on)| acc | (u64::from(on) << i));
        Discrete {
            bits,
            engine_gear: self.engine_gear,
            displayed_gear: self.displayed_gear,
            retarder_level: self.retarder_level,
            light_aux: (self.light_aux_front, self.light_aux_roof),
            cruise_kmh: kmh_whole(self.cruise_ms),
            job_rev: self.job_rev,
            bus_rev: self.bus_rev,
            event_id: self.events.last_id(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Discrete {
    bits: u64,
    engine_gear: i32,
    displayed_gear: i32,
    retarder_level: u32,
    light_aux: (u32, u32),
    cruise_kmh: i32,
    job_rev: u32,
    bus_rev: u32,
    event_id: u32,
}

/// Per-session values that never change between datagrams.
#[derive(Clone, Debug)]
pub struct SessionMeta {
    /// Random-ish id that changes every plugin load, so receivers can tell a
    /// restart (seq reset) from packet loss.
    pub sid: u32,
    /// `ets2`, `ats` or `other`.
    pub game: &'static str,
    /// Game telemetry schema version, e.g. `1.18`.
    pub game_ver: String,
}

/// Per-datagram envelope values.
#[derive(Clone, Copy, Debug)]
pub struct Envelope {
    pub seq: u64,
    pub ts_ms: u64,
    pub age_ms: u64,
    pub alive: bool,
}

// ---------------------------------------------------------------------------
// Wire format
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct Wire<'a> {
    schema: &'static str,
    schema_rev: u32,
    seq: u64,
    sid: u32,
    /// Unix time in ms when the datagram was sent.
    ts: u64,
    /// ms since the game thread last published a frame. Grows during loading
    /// screens or if the game hangs; use it to detect stale data.
    age_ms: u64,
    /// `false` only in the final datagram sent on plugin shutdown.
    alive: bool,
    game: &'static str,
    game_ver: &'a str,
    paused: bool,
    truck: bool,
    game_time_min: Option<u32>,
    drive: Drive,
    input: Controls,
    effective: Controls,
    fuel: Fuel,
    cruise: Cruise,
    ind: Indicators,
    axle: Axles,
    lights: Lights,
    warn: Warnings,
    nav: Nav,
    pos: Position,
    job: Option<JobWire<'a>>,
    rest_stop_min: Option<i32>,
    mandatory_break_min: Option<i32>,
    mp_offset_min: Option<i32>,
    bus: Option<BusWire>,
    over: Option<OverWire>,
    events: Vec<&'a GameEvent>,
}

#[derive(Serialize)]
struct BusWire {
    #[serde(flatten)]
    job: BusJob,
    satisfaction: Option<f32>,
}

/// Session totals above the speed ceiling; see `overspeed`.
#[derive(Serialize)]
struct OverWire {
    ceiling_kmh: f32,
    grace_s: f64,
    run_s: f64,
    total_s: f64,
    counted_s: f64,
    max_kmh: f32,
}

#[derive(Serialize)]
struct Position {
    x: f64,
    y: f64,
    z: f64,
    heading: f32,
    pitch: f32,
    roll: f32,
}

#[derive(Serialize)]
struct JobWire<'a> {
    kind: JobKind,
    src_city: &'a str,
    src_city_id: &'a str,
    src_company: &'a str,
    src_company_id: &'a str,
    dst_city: &'a str,
    dst_city_id: &'a str,
    dst_company: &'a str,
    dst_company_id: &'a str,
    cargo: &'a str,
    cargo_id: &'a str,
    cargo_mass_kg: f32,
    cargo_unit_mass_kg: f32,
    cargo_unit_count: u32,
    cargo_loaded: bool,
    income: u64,
    delivery_min: u32,
    planned_km: u32,
    market: &'a str,
    special: bool,
}

impl<'a> From<&'a JobInfo> for JobWire<'a> {
    fn from(j: &'a JobInfo) -> Self {
        Self {
            kind: j.kind,
            src_city: j.src_city.as_str(),
            src_city_id: j.src_city_id.as_str(),
            src_company: j.src_company.as_str(),
            src_company_id: j.src_company_id.as_str(),
            dst_city: j.dst_city.as_str(),
            dst_city_id: j.dst_city_id.as_str(),
            dst_company: j.dst_company.as_str(),
            dst_company_id: j.dst_company_id.as_str(),
            cargo: j.cargo.as_str(),
            cargo_id: j.cargo_id.as_str(),
            cargo_mass_kg: num(j.cargo_mass_kg, 1),
            cargo_unit_mass_kg: num(j.cargo_unit_mass_kg, 1),
            cargo_unit_count: j.cargo_unit_count,
            cargo_loaded: j.cargo_loaded,
            income: j.income,
            delivery_min: j.delivery_min,
            planned_km: j.planned_km,
            market: j.market.as_str(),
            special: j.special,
        }
    }
}

#[derive(Serialize)]
struct Drive {
    speed_ms: f32,
    speed_kmh: f32,
    rpm: f32,
    rpm_max: f32,
    gear: i32,
    dgear: Option<i32>,
    /// Dashboard-style label: `N`, `1`..`n`, `R1`..`Rn`.
    gear_label: String,
    gears_fwd: u32,
    gears_rev: u32,
}

#[derive(Serialize)]
struct Controls {
    steer: f32,
    throttle: f32,
    brake: f32,
    clutch: f32,
}

#[derive(Serialize)]
struct Fuel {
    l: f32,
    cap_l: f32,
    pct: f32,
    range_km: Option<f32>,
    avg_l100km: f32,
    warn: bool,
}

#[derive(Serialize)]
struct Cruise {
    on: bool,
    set_ms: f32,
    set_kmh: f32,
}

#[derive(Serialize)]
struct Indicators {
    lblinker: bool,
    rblinker: bool,
    hazard: Option<bool>,
    lblinker_lamp: Option<bool>,
    rblinker_lamp: Option<bool>,
    park_brake: bool,
    engine_brake: bool,
    retarder: u32,
    retarder_steps: u32,
    engine: bool,
    electric: bool,
    wipers: bool,
    diff_lock: Option<bool>,
}

/// Lift axles. `*_active` follows the control: `true` = the axle is down and
/// carries load, `false` = lifted. `*_indicator` is the dashboard lamp. `null`
/// without a truck or on a game that has no lift axle channels. The trailer
/// values mean something only while a trailer is attached.
#[derive(Serialize)]
struct Axles {
    truck_active: Option<bool>,
    truck_indicator: Option<bool>,
    trailer_active: Option<bool>,
    trailer_indicator: Option<bool>,
}

#[derive(Serialize)]
struct Lights {
    parking: bool,
    low: bool,
    high: bool,
    beacon: bool,
    brake: bool,
    reverse: bool,
    aux_front: u32,
    aux_roof: u32,
}

#[derive(Serialize)]
struct Warnings {
    air: bool,
    air_emerg: Option<bool>,
    oil: bool,
    water: bool,
    battery: bool,
    adblue: Option<bool>,
}

#[derive(Serialize)]
struct Nav {
    distance_km: Option<f32>,
    eta_real_s: Option<f64>,
    eta_at_ms: Option<u64>,
    limit_kmh: Option<f32>,
}

/// Sanitises and rounds a float for the wire: non-finite -> 0, magnitude
/// clamped to keep the text short, negative zero removed.
pub fn num(x: f32, decimals: i32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let scale = 10f32.powi(decimals);
    let v = (x.clamp(-1.0e6, 1.0e6) * scale).round() / scale;
    if v == 0.0 || !v.is_finite() { 0.0 } else { v }
}

fn num_f64(x: f64, decimals: i32) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let scale = 10f64.powi(decimals);
    let v = (x.clamp(-1.0e8, 1.0e8) * scale).round() / scale;
    if v == 0.0 || !v.is_finite() { 0.0 } else { v }
}

fn kmh(ms: f32) -> f32 {
    num(ms * 3.6, 1)
}

fn seconds(us: u64) -> f64 {
    num_f64(std::time::Duration::from_micros(us).as_secs_f64(), 2)
}

#[allow(clippy::cast_possible_truncation)] // bounded by num()'s clamp to 1e6
fn kmh_whole(ms: f32) -> i32 {
    num(ms * 3.6, 0) as i32
}

fn gear_label(gear: i32) -> String {
    match gear {
        0 => "N".to_owned(),
        g if g > 0 => g.to_string(),
        g => format!("R{}", g.unsigned_abs()),
    }
}

fn opt<T>(available: bool, value: T) -> Option<T> {
    available.then_some(value)
}

fn real_eta_seconds(snapshot: &Snapshot) -> Option<f64> {
    if !snapshot.caps.navigation_time || !snapshot.navigation_time_s.is_finite() || snapshot.navigation_time_s <= 0.0 {
        return None;
    }
    let scale = if snapshot.local_scale.is_finite() && snapshot.local_scale > 0.0 {
        f64::from(snapshot.local_scale)
    } else {
        1.0
    };
    let seconds = f64::from(snapshot.navigation_time_s) / scale;
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

pub fn encode(snapshot: &Snapshot, meta: &SessionMeta, env: Envelope) -> Vec<u8> {
    let s = snapshot.effective();
    let c = s.caps;
    let shown_gear = if c.displayed_gear {
        s.displayed_gear
    } else {
        s.engine_gear
    };
    let fuel_pct = if s.fuel_capacity_l > 0.0 {
        num(s.fuel_l / s.fuel_capacity_l * 100.0, 1).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let cruise_on = s.cruise_on();
    let eta_real_s = real_eta_seconds(&s);
    #[allow(clippy::cast_possible_truncation)] // range checked; float casts saturate
    let eta_at_ms = if s.paused {
        None
    } else {
        eta_real_s.and_then(|seconds| {
            let eta_ms = (seconds * 1000.0).round();
            (eta_ms.is_finite() && eta_ms >= 0.0 && eta_ms < u64::MAX as f64)
                .then(|| env.ts_ms.saturating_add(eta_ms as u64))
        })
    };

    let mut wire = Wire {
        schema: SCHEMA,
        schema_rev: SCHEMA_REV,
        seq: env.seq,
        sid: meta.sid,
        ts: env.ts_ms,
        age_ms: env.age_ms.min(3_600_000),
        alive: env.alive,
        game: meta.game,
        game_ver: &meta.game_ver,
        paused: s.paused,
        truck: s.truck_present,
        game_time_min: opt(c.game_time, s.game_time_min),
        drive: Drive {
            speed_ms: num(s.speed_ms, 2),
            speed_kmh: kmh(s.speed_ms),
            rpm: num(s.engine_rpm, 0),
            rpm_max: num(s.rpm_limit, 0),
            gear: s.engine_gear,
            dgear: opt(c.displayed_gear, s.displayed_gear),
            gear_label: gear_label(shown_gear),
            gears_fwd: s.forward_gears,
            gears_rev: s.reverse_gears,
        },
        input: Controls {
            steer: num(s.input_steering, 3),
            throttle: num(s.input_throttle, 3),
            brake: num(s.input_brake, 3),
            clutch: num(s.input_clutch, 3),
        },
        effective: Controls {
            steer: num(s.effective_steering, 3),
            throttle: num(s.effective_throttle, 3),
            brake: num(s.effective_brake, 3),
            clutch: num(s.effective_clutch, 3),
        },
        fuel: Fuel {
            l: num(s.fuel_l, 1),
            cap_l: num(s.fuel_capacity_l, 0),
            pct: fuel_pct,
            range_km: opt(c.fuel_range, num(s.fuel_range_km, 0)),
            avg_l100km: num(s.fuel_avg_l_per_km * 100.0, 1),
            warn: s.fuel_warning,
        },
        cruise: Cruise {
            on: cruise_on,
            set_ms: if cruise_on { num(s.cruise_ms, 2) } else { 0.0 },
            set_kmh: if cruise_on { kmh(s.cruise_ms) } else { 0.0 },
        },
        ind: Indicators {
            lblinker: s.lblinker,
            rblinker: s.rblinker,
            hazard: opt(c.hazard, s.hazard),
            lblinker_lamp: opt(c.blinker_lamps, s.lblinker_lamp),
            rblinker_lamp: opt(c.blinker_lamps, s.rblinker_lamp),
            park_brake: s.parking_brake,
            engine_brake: s.motor_brake,
            retarder: s.retarder_level,
            retarder_steps: s.retarder_steps,
            engine: s.engine_on,
            electric: s.electric_on,
            wipers: s.wipers,
            diff_lock: opt(c.diff_lock, s.diff_lock),
        },
        axle: {
            // Without a truck there is no axle to report.
            let known = c.lift_axle && s.truck_present;
            Axles {
                truck_active: opt(known, !s.lift_axle),
                truck_indicator: opt(known, s.lift_axle_indicator),
                trailer_active: opt(known, !s.trailer_lift_axle),
                trailer_indicator: opt(known, s.trailer_lift_axle_indicator),
            }
        },
        lights: Lights {
            parking: s.light_parking,
            low: s.light_low_beam,
            high: s.light_high_beam,
            beacon: s.light_beacon,
            brake: s.light_brake,
            reverse: s.light_reverse,
            aux_front: s.light_aux_front,
            aux_roof: s.light_aux_roof,
        },
        warn: Warnings {
            air: s.warn_air,
            air_emerg: opt(c.air_emergency, s.warn_air_emergency),
            oil: s.warn_oil,
            water: s.warn_water,
            battery: s.warn_battery,
            adblue: opt(c.adblue, s.warn_adblue),
        },
        nav: Nav {
            distance_km: opt(c.navigation_distance, num(s.navigation_distance_m / 1000.0, 1)),
            eta_real_s,
            eta_at_ms,
            limit_kmh: opt(c.navigation, kmh(s.nav_speed_limit_ms)),
        },
        pos: Position {
            x: num_f64(s.pos_x, 2),
            y: num_f64(s.pos_y, 2),
            z: num_f64(s.pos_z, 2),
            heading: num(s.pos_heading, 4),
            pitch: num(s.pos_pitch, 4),
            roll: num(s.pos_roll, 4),
        },
        job: s.job_present.then(|| JobWire::from(&s.job)),
        rest_stop_min: s.rest_stop_min.filter(|_| c.rest_stop),
        mandatory_break_min: s.mandatory_break_min,
        mp_offset_min: s.mp_offset_min,
        bus: s.bus.map(|job| BusWire { job, satisfaction: s.bus_satisfaction.map(|v| num(v, 4)) }),
        over: (s.over.ceiling_ms > 0.0).then(|| OverWire {
            ceiling_kmh: kmh(s.over.ceiling_ms),
            grace_s: seconds(s.over.grace_us),
            run_s: seconds(s.over.run_us),
            total_s: seconds(s.over.total_us),
            counted_s: seconds(s.over.counted_us),
            max_kmh: kmh(s.over.max_ms),
        }),
        events: Vec::new(),
    };
    if s.events.fresh().next().is_some() {
        let base = serde_json::to_vec(&wire).map_or(MAX_DATAGRAM, |b| b.len());
        wire.events = s.events.fitting(MAX_DATAGRAM.saturating_sub(base), env.seq);
    }

    // Serialising plain structs of numbers/bools/short strings cannot fail;
    // fall back to a minimal valid object rather than panicking regardless.
    serde_json::to_vec(&wire).unwrap_or_else(|_| {
        format!(
            "{{\"schema\":\"{SCHEMA}\",\"seq\":{},\"sid\":{},\"error\":\"encode\"}}",
            env.seq, meta.sid
        )
        .into_bytes()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Cancelled, Crossing, EventKind, Finished};
    use serde_json::Value;

    const ALL_CAPS: Caps = Caps {
        displayed_gear: true,
        hazard: true,
        blinker_lamps: true,
        fuel_range: true,
        adblue: true,
        air_emergency: true,
        diff_lock: true,
        lift_axle: true,
        navigation: true,
        navigation_distance: true,
        navigation_time: true,
        rest_stop: true,
        game_time: true,
    };

    fn meta() -> SessionMeta {
        SessionMeta {
            sid: u32::MAX,
            game: "other",
            game_ver: "4294967295.4294967295".to_owned(),
        }
    }

    fn env() -> Envelope {
        Envelope {
            seq: u64::MAX,
            ts_ms: u64::MAX,
            age_ms: u64::MAX,
            alive: true,
        }
    }

    fn parse(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).expect("valid JSON")
    }

    /// Every field at its longest textual form must still fit one datagram.
    #[test]
    fn worst_case_payload_fits_datagram() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        s.paused = false;
        let f = -987_654.3_f32;
        s.fuel_capacity_l = f;
        s.rpm_limit = f;
        s.speed_ms = f;
        s.engine_rpm = f;
        s.engine_gear = i32::MIN;
        s.displayed_gear = i32::MIN;
        s.input_steering = -0.123_456;
        s.input_throttle = -0.123_456;
        s.input_brake = -0.123_456;
        s.input_clutch = -0.123_456;
        s.effective_steering = -0.123_456;
        s.effective_throttle = -0.123_456;
        s.effective_brake = -0.123_456;
        s.effective_clutch = -0.123_456;
        s.fuel_l = f;
        s.fuel_avg_l_per_km = f;
        s.fuel_range_km = f;
        s.cruise_ms = 987_654.3;
        s.nav_speed_limit_ms = f;
        s.navigation_distance_m = 12_345.0;
        s.game_time_min = 1_470;
        s.rest_stop_min = Some(i32::MIN);
        s.mandatory_break_min = Some(i32::MIN);
        s.mp_offset_min = Some(i32::MIN);
        s.over = Overspeed {
            ceiling_ms: 27.777_777,
            grace_us: u64::MAX,
            run_us: u64::MAX,
            total_us: u64::MAX,
            counted_us: u64::MAX,
            max_ms: 987_654.3,
        };
        s.retarder_level = u32::MAX;
        s.retarder_steps = u32::MAX;
        s.forward_gears = u32::MAX;
        s.reverse_gears = u32::MAX;
        s.light_aux_front = u32::MAX;
        s.light_aux_roof = u32::MAX;
        s.pos_x = -99_999_999.99;
        s.pos_y = -99_999_999.99;
        s.pos_z = -99_999_999.99;
        s.pos_heading = -0.1234;
        s.pos_pitch = -0.1234;
        s.pos_roll = -0.1234;
        s.job_present = true;
        s.job = JobInfo {
            kind: JobKind::Freight,
            src_city: FixedStr::from_str_trunc(&"S".repeat(64)),
            src_city_id: FixedStr::from_str_trunc(&"s".repeat(48)),
            src_company: FixedStr::from_str_trunc(&"C".repeat(64)),
            src_company_id: FixedStr::from_str_trunc(&"c".repeat(48)),
            dst_city: FixedStr::from_str_trunc(&"D".repeat(64)),
            dst_city_id: FixedStr::from_str_trunc(&"d".repeat(48)),
            dst_company: FixedStr::from_str_trunc(&"K".repeat(64)),
            dst_company_id: FixedStr::from_str_trunc(&"k".repeat(48)),
            cargo: FixedStr::from_str_trunc(&"G".repeat(64)),
            cargo_id: FixedStr::from_str_trunc(&"g".repeat(48)),
            cargo_mass_kg: f,
            cargo_unit_mass_kg: f,
            cargo_unit_count: u32::MAX,
            cargo_loaded: false,
            income: u64::MAX,
            delivery_min: u32::MAX,
            planned_km: u32::MAX,
            market: FixedStr::from_str_trunc(&"m".repeat(32)),
            special: false,
        };
        // longest bool spelling everywhere
        s.fuel_warning = false;

        let bytes = encode(&s, &meta(), env());
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(
            bytes.len() < 3072,
            "payload is {} bytes: {text}",
            bytes.len()
        );
        let v = parse(&bytes);
        assert_eq!(v["schema"], SCHEMA);
        assert_eq!(v["schema_rev"], SCHEMA_REV);
        assert_eq!(v["drive"]["gear_label"], "R2147483648");

        // Full event log on top: still one datagram, and every event gets through.
        let crossing = Crossing {
            amount: Some(i64::MIN),
            src: FixedStr::from_str_trunc(&"A".repeat(64)),
            src_id: FixedStr::from_str_trunc(&"a".repeat(48)),
            dst: FixedStr::from_str_trunc(&"B".repeat(64)),
            dst_id: FixedStr::from_str_trunc(&"b".repeat(48)),
        };
        for _ in 0..8 {
            s.events.push(EventKind::Ferry(crossing), u64::MAX, Some(u32::MAX));
        }
        let mut seen = std::collections::BTreeSet::new();
        for seq in 0..8 {
            let bytes = encode(&s, &meta(), Envelope { seq, ..env() });
            assert!(bytes.len() <= MAX_DATAGRAM, "{} bytes", bytes.len());
            for e in parse(&bytes)["events"].as_array().unwrap() {
                seen.insert(e["id"].as_u64().unwrap());
            }
        }
        assert_eq!(seen.len(), 8);
    }

    /// Events and counters must survive the menu: a job can end there.
    #[test]
    fn events_and_overspeed_stay_without_a_truck() {
        let mut s = Snapshot::new(ALL_CAPS);
        let before = s.discrete();
        s.over = Overspeed::new(100.0 / 3.6, 10_000_000);
        s.over.update(30.0, 1_500_000);
        s.events.push(EventKind::JobCancelled(Cancelled { penalty: Some(-5) }), 9, Some(3));
        assert_ne!(before, s.discrete(), "an event wakes the worker");
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["truck"], false);
        assert_eq!(v["events"][0]["penalty"], -5);
        assert_eq!(v["over"]["ceiling_kmh"], 100.0);
        assert_eq!(v["over"]["total_s"], 1.5);
        assert_eq!(v["over"]["counted_s"], 0.0);
        assert!(parse(&encode(&Snapshot::new(ALL_CAPS), &meta(), env()))["over"].is_null());
    }

    #[test]
    fn bus_job_encodes_and_missing_rest_is_null() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        s.bus = Some(BusJob { stages: 3, stage: 1, arrival_min: Some(900), ..BusJob::default() });
        s.bus_satisfaction = Some(0.875);
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["bus"]["stage"], 1);
        assert_eq!(v["bus"]["arrival_min"], 900);
        assert_eq!(v["bus"]["satisfaction"], 0.875);
        assert!(v["rest_stop_min"].is_null(), "no value must not look like 0 minutes left");
    }

    /// Fuzz: any bit pattern in the input structs gives one valid JSON
    /// datagram. Fixed seed, so a failure repeats.
    #[test]
    #[allow(clippy::cast_possible_truncation)] // random bits
    fn random_input_always_encodes_to_valid_json() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn f32(&mut self) -> f32 {
                f32::from_bits(self.next() as u32)
            }
            fn opt<T>(&mut self, f: impl Fn(&mut Self) -> T) -> Option<T> {
                (self.next() % 3 > 0).then(|| f(self))
            }
            fn text<const N: usize>(&mut self) -> FixedStr<N> {
                let n = self.next() % 90;
                // Half plain, half anything, control characters and quotes included.
                let wild = self.next() % 2 == 0;
                let s: String = (0..n)
                    .filter_map(|_| {
                        let v = self.next() as u32;
                        if wild { char::from_u32(v % 0x3000) } else { char::from_u32(0x61 + v % 26) }
                    })
                    .collect();
                FixedStr::from_str_trunc(&s)
            }
            fn event(&mut self) -> EventKind {
                let done = Finished {
                    revenue: self.opt(|r| r.next() as i64),
                    xp: self.opt(|r| r.next() as i32),
                    distance_km: self.opt(Self::f32),
                    time_min: self.opt(|r| r.next() as u32),
                    cargo_damage: self.opt(Self::f32),
                    vehicle_damage: self.opt(Self::f32),
                    satisfaction: self.opt(Self::f32),
                    auto_park: self.opt(|r| r.next() % 2 == 0),
                    auto_load: self.opt(|r| r.next() % 2 == 0),
                };
                let amount = self.opt(|r| r.next() as i64);
                let crossing =
                    Crossing { amount, src: self.text(), src_id: self.text(), dst: self.text(), dst_id: self.text() };
                match self.next() % 7 {
                    0 => EventKind::JobDelivered(done),
                    1 => EventKind::BusJobCompleted(done),
                    2 => EventKind::CarJobCancelled(Cancelled { penalty: amount }),
                    3 => EventKind::Fined { offence: self.text(), amount },
                    4 => EventKind::Ferry(crossing),
                    5 => EventKind::Tollgate { amount },
                    _ => EventKind::Other { name: self.text() },
                }
            }
        }
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        for round in 0..5_000 {
            let mut s = Snapshot::new(if round % 2 == 0 { ALL_CAPS } else { Caps::default() });
            s.truck_present = r.next() % 4 > 0;
            s.speed_ms = r.f32();
            s.cruise_ms = r.f32();
            s.fuel_l = r.f32();
            s.fuel_capacity_l = r.f32();
            s.engine_gear = r.next() as i32;
            s.navigation_time_s = r.f32();
            s.local_scale = r.f32();
            s.pos_x = f64::from_bits(r.next());
            s.rest_stop_min = r.opt(|r| r.next() as i32);
            s.bus_satisfaction = r.opt(Rng::f32);
            s.over = Overspeed::new(r.f32(), r.next());
            for _ in 0..4 {
                s.over.update(r.f32(), r.next());
            }
            let (src_city, cargo, market) = (r.text(), r.text(), r.text());
            s.job_present = r.next() % 2 == 0;
            s.job = JobInfo { src_city, cargo, market, cargo_mass_kg: r.f32(), ..JobInfo::default() };
            s.bus = r.opt(|r| BusJob { stage: r.next() as u32, src: r.text(), dst: r.text(), ..BusJob::default() });
            for _ in 0..r.next() % 10 {
                let (kind, ts) = (r.event(), r.next());
                s.events.push(kind, ts, None);
            }
            let bytes = encode(&s, &meta(), Envelope { seq: r.next(), ts_ms: r.next(), age_ms: r.next(), alive: true });
            assert!(bytes.len() <= MAX_DATAGRAM, "round {round}: {} bytes", bytes.len());
            let v = parse(&bytes);
            assert_eq!(v["schema"], SCHEMA, "round {round}");
            assert!(v["events"].is_array(), "round {round}");
        }
    }

    #[test]
    fn non_finite_values_encode_as_valid_json() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        s.speed_ms = f32::NAN;
        s.engine_rpm = f32::INFINITY;
        s.fuel_l = f32::NEG_INFINITY;
        s.fuel_capacity_l = 0.0; // division guard
        s.cruise_ms = f32::NAN;
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["drive"]["speed_kmh"], 0.0);
        assert_eq!(v["drive"]["rpm"], 0.0);
        assert_eq!(v["fuel"]["pct"], 0.0);
        assert_eq!(v["cruise"]["on"], false);
    }

    #[test]
    fn menu_state_uses_safe_defaults_and_hides_stale_values() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.speed_ms = 25.0;
        s.hazard = true;
        s.cruise_ms = 22.22;
        s.truck_present = false; // e.g. main menu
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["paused"], true);
        assert_eq!(v["truck"], false);
        assert_eq!(v["drive"]["speed_kmh"], 0.0);
        assert_eq!(v["drive"]["gear_label"], "N");
        assert_eq!(v["ind"]["hazard"], false);
        assert_eq!(v["cruise"]["on"], false);
    }

    #[test]
    fn unavailable_channels_are_null() {
        let mut s = Snapshot::new(Caps::default());
        s.truck_present = true;
        s.engine_gear = -1;
        let v = parse(&encode(&s, &meta(), env()));
        assert!(v["ind"]["hazard"].is_null());
        assert!(v["drive"]["dgear"].is_null());
        assert!(v["nav"]["limit_kmh"].is_null());
        assert!(v["nav"]["distance_km"].is_null());
        assert!(v["nav"]["eta_real_s"].is_null());
        assert!(v["nav"]["eta_at_ms"].is_null());
        assert!(v["rest_stop_min"].is_null());
        assert!(v["game_time_min"].is_null());
        assert_eq!(v["drive"]["gear_label"], "R1");
    }

    #[test]
    fn lift_axles_report_active_when_down_and_are_null_without_a_truck_or_the_channels() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        let v = parse(&encode(&s, &meta(), env()));
        // Down is the normal state: active, lamps off.
        assert_eq!(v["axle"]["truck_active"], true);
        assert_eq!(v["axle"]["trailer_active"], true);
        assert_eq!(v["axle"]["truck_indicator"], false);
        assert_eq!(v["axle"]["trailer_indicator"], false);

        s.lift_axle = true;
        s.lift_axle_indicator = true;
        s.trailer_lift_axle = true;
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["axle"]["truck_active"], false);
        assert_eq!(v["axle"]["truck_indicator"], true);
        assert_eq!(v["axle"]["trailer_active"], false);
        assert_eq!(v["axle"]["trailer_indicator"], false);

        // The truck is gone (menu): nothing is reported, not a stale value.
        s.truck_present = false;
        let v = parse(&encode(&s, &meta(), env()));
        assert!(v["axle"]["truck_active"].is_null() && v["axle"]["trailer_active"].is_null());
        // A game without the channels.
        let mut old = Snapshot::new(Caps::default());
        old.truck_present = true;
        let v = parse(&encode(&old, &meta(), env()));
        for key in ["truck_active", "truck_indicator", "trailer_active", "trailer_indicator"] {
            assert!(v["axle"][key].is_null(), "{key}");
        }
        // Wipers and the engine brake keep their place.
        assert!(v["ind"]["wipers"].is_boolean() && v["ind"]["engine_brake"].is_boolean());
    }

    #[test]
    fn cruise_and_indicators_normalise() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        s.paused = false;
        s.cruise_ms = 80.0 / 3.6;
        s.lblinker = true;
        s.hazard = true;
        s.retarder_level = 2;
        s.retarder_steps = 4;
        s.rest_stop_min = Some(275);
        s.navigation_distance_m = 12_345.0;
        s.game_time_min = 1_470;
        s.fuel_l = 300.0;
        s.fuel_capacity_l = 600.0;
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["cruise"]["on"], true);
        assert_eq!(v["cruise"]["set_kmh"], 80.0);
        assert_eq!(v["ind"]["lblinker"], true);
        assert_eq!(v["ind"]["hazard"], true);
        assert_eq!(v["ind"]["retarder"], 2);
        assert_eq!(v["rest_stop_min"], 275);
        assert_eq!(v["game_time_min"], 1_470);
        assert_eq!(v["nav"]["distance_km"], 12.3);
        assert_eq!(v["fuel"]["pct"], 50.0);
    }

    #[test]
    fn navigation_eta_converts_to_real_seconds_and_arrival_timestamp() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        s.paused = false;
        s.navigation_time_s = 7_200.0;
        s.local_scale = 2.0;
        let e = Envelope { ts_ms: 1_000_000, ..env() };
        let v = parse(&encode(&s, &meta(), e));
        assert_eq!(v["nav"]["eta_real_s"], 3_600.0);
        assert_eq!(v["nav"]["eta_at_ms"], 4_600_000_u64);

        s.paused = true;
        let v = parse(&encode(&s, &meta(), e));
        assert_eq!(v["nav"]["eta_real_s"], 3_600.0);
        assert!(v["nav"]["eta_at_ms"].is_null());
    }

    #[test]
    fn job_and_position_encode_and_truncate_utf8_safely() {
        let mut s = Snapshot::new(ALL_CAPS);
        s.truck_present = true;
        s.paused = false;
        s.pos_x = 1234.567;
        s.pos_y = 42.1;
        s.pos_z = -9876.543;
        s.pos_heading = 0.25;
        s.job_present = true;
        s.job = JobInfo {
            kind: JobKind::Car,
            src_city: FixedStr::from_str_trunc("München"),
            src_city_id: FixedStr::from_str_trunc("munich"),
            src_company: FixedStr::from_str_trunc("Tradeaux"),
            src_company_id: FixedStr::from_str_trunc("tradeaux"),
            dst_city: FixedStr::from_str_trunc("Paris"),
            dst_city_id: FixedStr::from_str_trunc("paris"),
            dst_company: FixedStr::from_str_trunc("Stokes"),
            dst_company_id: FixedStr::from_str_trunc("stokes"),
            cargo: FixedStr::from_str_trunc("Electronics"),
            cargo_id: FixedStr::from_str_trunc("electronics"),
            cargo_mass_kg: 12_500.0,
            cargo_unit_mass_kg: 1_250.0,
            cargo_unit_count: 10,
            cargo_loaded: true,
            income: 15_420,
            delivery_min: 2_880,
            planned_km: 1_050,
            market: FixedStr::from_str_trunc("freight_market"),
            special: false,
        };
        let v = parse(&encode(&s, &meta(), env()));
        assert_eq!(v["pos"]["x"], 1234.57);
        assert_eq!(v["pos"]["z"], -9876.54);
        assert_eq!(v["job"]["kind"], "car");
        assert_eq!(v["job"]["src_city"], "München");
        assert_eq!(v["job"]["dst_city"], "Paris");
        assert_eq!(v["job"]["cargo"], "Electronics");
        assert_eq!(v["job"]["cargo_mass_kg"], 12_500.0);
        assert_eq!(v["job"]["income"], 15_420);

        // UTF-8 multibyte truncation never panics or splits a char
        let long_utf8 = "ä".repeat(50); // 100 bytes
        let trunc = FixedStr::<64>::from_str_trunc(&long_utf8);
        assert_eq!(trunc.as_str().len(), 64);

        // No job -> null
        s.job_present = false;
        let v = parse(&encode(&s, &meta(), env()));
        assert!(v["job"].is_null());
    }

    #[test]
    fn discrete_changes_on_toggles_only() {
        let mut s = Snapshot::new(ALL_CAPS);
        let before = s.discrete();
        s.speed_ms = 12.3; // continuous: no wake
        assert_eq!(before, s.discrete());
        s.hazard = true;
        assert_ne!(before, s.discrete());
        // A lift axle control, its lamp, and the same for the trailer: each wakes the worker.
        let toggles: [fn(&mut Snapshot); 4] = [
            |s| s.lift_axle = true,
            |s| s.lift_axle_indicator = true,
            |s| s.trailer_lift_axle = true,
            |s| s.trailer_lift_axle_indicator = true,
        ];
        for toggle in toggles {
            let mut s = Snapshot::new(ALL_CAPS);
            let before = s.discrete();
            toggle(&mut s);
            assert_ne!(before, s.discrete());
        }
    }
}
