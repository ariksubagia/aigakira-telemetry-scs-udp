#![forbid(unsafe_code)]
//! SCS telemetry plugin: subscriptions, channel routing and lifecycle.
//!
//! Every hook here runs on the game main thread inside the framework's
//! `catch_unwind`. Hooks only copy values into a plain `Snapshot` and hand it
//! to the worker with non-blocking primitives; no I/O, no allocation on the
//! per-channel path.

use std::time::{SystemTime, UNIX_EPOCH};

use scs_sdk_plugin::sdk::channels::{common as c, truck as t};
use scs_sdk_plugin::sdk::configuration::{attributes as attr, ids};
use scs_sdk_plugin::sdk::gameplay::{attributes as ga, events as ge};
use scs_sdk_plugin::sdk::{Attribute, ChannelFlags, SdkIndex, SdkValue, StringValue, TelemetryApiVersion, game};
use scs_sdk_plugin::{
    ChannelUpdate, ConfigurationEvent, Game, GameCompatibility, GameplayEvent, PluginCompatibility, PluginContext, PluginMetadata,
    PluginResult, TelemetryEvent, TelemetryEventKind, TelemetryPlugin,
};

use crate::config::Config;
use crate::events::{Cancelled, Crossing, EventKind, Finished};
use crate::overspeed::{FrameClock, Limits};
use crate::panics;
use crate::sdk_ext as ext;
use crate::settings::{self, TrackingSettings};
use crate::snapshot::{
    BusJob, BusRoute, BusStop, Caps, Discrete, FixedStr, JobInfo, JobKind, JobRecord, MAX_STOPS, SessionMeta, Snapshot,
};
use crate::tracking::{self, Record};
use crate::worker::{self, Link};

const LOG_PREFIX: &str = "[aigakira-udp]";

// Minimum schema 1.00 for both games: every channel newer than that is
// subscribed as optional and reported as `null` when the game lacks it.
static SUPPORTED_GAMES: [GameCompatibility; 2] = [
    GameCompatibility::new(Game::EuroTruckSimulator2, game::ets2::V1_00),
    GameCompatibility::new(Game::AmericanTruckSimulator, game::ats::V1_00),
];

#[derive(Default)]
pub struct AigakiraPlugin {
    snap: Snapshot,
    last_discrete: Option<Discrete>,
    link: Option<Link>,
    tracking: Option<tracking::Link>,
    limits: Limits,
    clock: FrameClock,
    /// Game time that passed up to the frame being collected.
    step_us: u64,
}

impl AigakiraPlugin {
    fn publish(&mut self) {
        let discrete = self.snap.discrete();
        let changed = self.last_discrete != Some(discrete);
        let udp = self.link.as_ref().is_none_or(|l| l.publish(&self.snap, changed));
        let tracking = self.tracking.as_ref().is_none_or(|l| l.publish(&self.snap, changed));
        if udp && tracking {
            self.last_discrete = Some(discrete);
        }
    }

    fn record(&mut self, record: Record) {
        if let Some(link) = &mut self.tracking {
            link.record(record);
        }
    }

    fn bus(&mut self, cfg: ConfigurationEvent<'_>) {
        let route = cfg.has_attributes().then(|| bus_route(cfg));
        let s = &mut self.snap;
        // The game also reports "no coach job" when there was none.
        let news = route.is_some() || s.bus.is_some();
        s.bus_rev = s.bus_rev.wrapping_add(1);
        s.bus = cfg.has_attributes().then(|| bus_job(cfg));
        if news {
            self.record(Record::Bus { bus: route });
        }
        self.publish();
    }

    fn job(&mut self, cfg: ConfigurationEvent<'_>, kind: JobKind) {
        let s = &mut self.snap;
        let had_job = s.job_present;
        let mut record = None;
        if cfg.has_attributes() {
            s.job_present = true;
            s.job = job_info(cfg, kind);
            record = Some(Box::new(JobRecord {
                job: s.job,
                prio_cargo: cfg.get(ext::PRIO_CARGO),
                prio_time: cfg.get(ext::PRIO_TIME),
                prio_vehicle: cfg.get(ext::PRIO_VEHICLE),
            }));
        } else if !s.job_present || s.job.kind == kind {
            s.job_present = false;
            s.job = JobInfo::default();
        } else {
            // "No car job" while a freight job runs (or the other way round).
            return;
        }
        s.job_rev = s.job_rev.wrapping_add(1);
        if had_job || record.is_some() {
            self.record(Record::Job { job: record });
        }
        self.publish();
    }
}

#[allow(clippy::cast_possible_truncation)] // only needs to differ between sessions
fn session_id() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() ^ (d.as_secs() as u32));
    nanos ^ std::process::id().rotate_left(16)
}

/// From the settings file, which has one ceiling per game.
fn limits(t: &TrackingSettings, game: Game) -> Limits {
    let ceiling_ms = match game {
        Game::EuroTruckSimulator2 => t.ceiling_ets2_kmh / 3.6,
        Game::AmericanTruckSimulator => t.ceiling_ats_mph * 0.447_04,
        Game::Other => 0.0,
    };
    Limits::new(ceiling_ms, ceiling_ms, t.grace_s)
}

fn fixed<const N: usize>(v: Option<&std::ffi::CStr>) -> FixedStr<N> {
    v.map_or(FixedStr::EMPTY, |c| FixedStr::from_str_trunc(&c.to_string_lossy()))
}

/// `job` and `car_job` share most attributes; missing ones stay empty.
fn job_info(cfg: ConfigurationEvent<'_>, kind: JobKind) -> JobInfo {
    let market = match kind {
        JobKind::Freight => attr::JOB_MARKET,
        JobKind::Car => ext::CAR_JOB_MARKET,
    };
    JobInfo {
        kind,
        src_city: fixed(cfg.get(attr::SOURCE_CITY)),
        src_city_id: fixed(cfg.get(attr::SOURCE_CITY_ID)),
        src_company: fixed(cfg.get(attr::SOURCE_COMPANY)),
        src_company_id: fixed(cfg.get(attr::SOURCE_COMPANY_ID)),
        dst_city: fixed(cfg.get(attr::DESTINATION_CITY)),
        dst_city_id: fixed(cfg.get(attr::DESTINATION_CITY_ID)),
        dst_company: fixed(cfg.get(attr::DESTINATION_COMPANY)),
        dst_company_id: fixed(cfg.get(attr::DESTINATION_COMPANY_ID)),
        cargo: fixed(cfg.get(attr::CARGO)),
        cargo_id: fixed(cfg.get(attr::CARGO_ID)),
        cargo_mass_kg: cfg.get(attr::CARGO_MASS).unwrap_or(0.0),
        cargo_unit_mass_kg: cfg.get(attr::CARGO_UNIT_MASS).unwrap_or(0.0),
        cargo_unit_count: cfg.get(attr::CARGO_UNIT_COUNT).unwrap_or(0),
        cargo_loaded: cfg.get(attr::IS_CARGO_LOADED).unwrap_or(false),
        income: cfg.get(attr::INCOME).unwrap_or(0),
        delivery_min: cfg.get(attr::DELIVERY_TIME).unwrap_or(0),
        planned_km: cfg.get(attr::PLANNED_DISTANCE_KM).unwrap_or(0),
        market: fixed(cfg.get(market)),
        special: cfg.get(attr::SPECIAL_JOB).unwrap_or(false),
    }
}

fn bus_job(cfg: ConfigurationEvent<'_>) -> BusJob {
    let stage = cfg.get(ext::BUS_STAGES_CURRENT).unwrap_or(0);
    let now = SdkIndex::new(stage);
    let prev = stage.checked_sub(1).and_then(SdkIndex::new);
    fn at<'a, T: SdkValue>(
        cfg: ConfigurationEvent<'a>,
        i: Option<SdkIndex>,
        a: Attribute<T>,
    ) -> Option<T::Decoded<'a>> {
        cfg.get_at(a, i?)
    }
    BusJob {
        stages: cfg.get(ext::BUS_STAGES_COUNT).unwrap_or(0),
        stage,
        market: fixed(cfg.get(ext::BUS_JOB_MARKET)),
        income: cfg.get(attr::INCOME),
        planned_km: cfg.get(attr::PLANNED_DISTANCE_KM),
        src: fixed(at(cfg, now, ext::SOURCE_STOP_NAME)),
        src_id: fixed(at(cfg, now, ext::SOURCE_STOP_ID)),
        dst: fixed(at(cfg, now, ext::DESTINATION_STOP_NAME)),
        dst_id: fixed(at(cfg, now, ext::DESTINATION_STOP_ID)),
        departure_min: at(cfg, now, ext::DEPARTURE_PLANNED),
        departed_min: at(cfg, now, ext::DEPARTURE_ACTUAL),
        arrival_min: at(cfg, now, ext::ARRIVAL_PLANNED),
        arrived_min: at(cfg, now, ext::ARRIVAL_ACTUAL),
        passengers_in: at(cfg, now, ext::PASSENGERS_IN),
        passengers_out: at(cfg, now, ext::PASSENGERS_OUT),
        prev_arrival_min: at(cfg, prev, ext::ARRIVAL_PLANNED),
        prev_arrived_min: at(cfg, prev, ext::ARRIVAL_ACTUAL),
    }
}

/// The whole coach job; `bus_job` has only the current stage.
fn bus_route(cfg: ConfigurationEvent<'_>) -> BusRoute {
    let stages = cfg.get(ext::BUS_STAGES_COUNT).unwrap_or(0);
    let stop = |i: SdkIndex| BusStop {
        src: fixed(cfg.get_at(ext::SOURCE_STOP_NAME, i)),
        src_id: fixed(cfg.get_at(ext::SOURCE_STOP_ID, i)),
        dst: fixed(cfg.get_at(ext::DESTINATION_STOP_NAME, i)),
        dst_id: fixed(cfg.get_at(ext::DESTINATION_STOP_ID, i)),
        departure_min: cfg.get_at(ext::DEPARTURE_PLANNED, i),
        departed_min: cfg.get_at(ext::DEPARTURE_ACTUAL, i),
        arrival_min: cfg.get_at(ext::ARRIVAL_PLANNED, i),
        arrived_min: cfg.get_at(ext::ARRIVAL_ACTUAL, i),
        passengers_in: cfg.get_at(ext::PASSENGERS_IN, i),
        passengers_out: cfg.get_at(ext::PASSENGERS_OUT, i),
    };
    BusRoute {
        stages,
        stage: cfg.get(ext::BUS_STAGES_CURRENT).unwrap_or(0),
        market: fixed(cfg.get(ext::BUS_JOB_MARKET)),
        income: cfg.get(attr::INCOME),
        planned_km: cfg.get(attr::PLANNED_DISTANCE_KM),
        stops: (0..stages.min(MAX_STOPS)).filter_map(SdkIndex::new).map(stop).collect(),
    }
}

fn event_kind(e: GameplayEvent<'_>) -> EventKind {
    fn text<const N: usize>(e: GameplayEvent<'_>, a: Attribute<StringValue>) -> FixedStr<N> {
        fixed(e.get(a))
    }
    let finished = || Finished {
        revenue: e.get(ga::REVENUE),
        xp: e.get(ga::EARNED_XP),
        distance_km: e.get(ga::DISTANCE_KM),
        time_min: e.get(ga::DELIVERY_TIME),
        cargo_damage: e.get(ga::CARGO_DAMAGE),
        vehicle_damage: e.get(ext::VEHICLE_DAMAGE),
        satisfaction: e.get(ext::PASSENGER_SATISFACTION),
        auto_park: e.get(ga::AUTO_PARK_USED),
        auto_load: e.get(ga::AUTO_LOAD_USED),
    };
    let cancelled = || Cancelled { penalty: e.get(ga::CANCEL_PENALTY) };
    let crossing = || Crossing {
        amount: e.get(ga::PAY_AMOUNT),
        src: text(e, ga::SOURCE_NAME),
        src_id: text(e, ga::SOURCE_ID),
        dst: text(e, ga::TARGET_NAME),
        dst_id: text(e, ga::TARGET_ID),
    };
    if e.is(ge::JOB_DELIVERED) {
        EventKind::JobDelivered(finished())
    } else if e.is(ge::JOB_CANCELLED) {
        EventKind::JobCancelled(cancelled())
    } else if e.is(ext::CAR_JOB_DELIVERED) {
        EventKind::CarJobDelivered(finished())
    } else if e.is(ext::CAR_JOB_CANCELLED) {
        EventKind::CarJobCancelled(cancelled())
    } else if e.is(ext::BUS_JOB_COMPLETED) {
        EventKind::BusJobCompleted(finished())
    } else if e.is(ext::BUS_JOB_CANCELLED) {
        EventKind::BusJobCancelled(cancelled())
    } else if e.is(ge::PLAYER_FINED) {
        EventKind::Fined { offence: text(e, ga::FINE_OFFENCE), amount: e.get(ga::FINE_AMOUNT) }
    } else if e.is(ge::PLAYER_TOLLGATE_PAID) {
        EventKind::Tollgate { amount: e.get(ga::PAY_AMOUNT) }
    } else if e.is(ge::PLAYER_USE_FERRY) {
        EventKind::Ferry(crossing())
    } else if e.is(ge::PLAYER_USE_TRAIN) {
        EventKind::Train(crossing())
    } else {
        EventKind::Other { name: FixedStr::from_str_trunc(&e.id()) }
    }
}

impl TelemetryPlugin for AigakiraPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::new("aigakira-telemetry-udp", env!("CARGO_PKG_VERSION"))
    }

    fn compatibility(&self) -> PluginCompatibility {
        PluginCompatibility::new(TelemetryApiVersion::V1_00, &SUPPORTED_GAMES)
    }

    fn initialize(&mut self, ctx: &mut PluginContext<'_>) -> PluginResult {
        panics::install();
        let info = ctx.game();
        let caps = Caps {
            displayed_gear: info.supports(t::DISPLAYED_GEAR.availability()),
            hazard: info.supports(t::HAZARD_WARNING.availability()),
            blinker_lamps: info.supports(t::LIGHT_LBLINKER.availability()),
            fuel_range: info.supports(t::FUEL_RANGE.availability()),
            adblue: info.supports(t::ADBLUE_WARNING.availability()),
            air_emergency: info.supports(t::BRAKE_AIR_PRESSURE_EMERGENCY.availability()),
            diff_lock: info.supports(t::DIFFERENTIAL_LOCK.availability()),
            lift_axle: info.supports(t::LIFT_AXLE.availability()),
            navigation: info.supports(t::NAVIGATION_SPEED_LIMIT.availability()),
            navigation_distance: info.supports(t::NAVIGATION_DISTANCE.availability()),
            navigation_time: info.supports(t::NAVIGATION_TIME.availability()),
            rest_stop: info.supports(c::NEXT_REST_STOP.availability()),
            game_time: info.supports(c::GAME_TIME.availability()),
        };
        let meta = SessionMeta {
            sid: session_id(),
            game: match info.kind() {
                Game::EuroTruckSimulator2 => "ets2",
                Game::AmericanTruckSimulator => "ats",
                Game::Other => "other",
            },
            game_ver: info.schema_version().to_string(),
        };
        let game_kind = info.kind();
        let game_name = info.name().to_owned();
        self.snap = Snapshot::new(caps);
        self.last_discrete = None;
        self.clock = FrameClock::default();
        self.step_us = 0;

        // Events. FrameEnd = all channel callbacks of this frame delivered.
        ctx.subscribe_event(TelemetryEventKind::FrameEnd)?;
        ctx.subscribe_event(TelemetryEventKind::Paused)?;
        ctx.subscribe_event(TelemetryEventKind::Started)?;
        ctx.subscribe_event(TelemetryEventKind::Configuration)?;
        ctx.subscribe_event(TelemetryEventKind::FrameStart)?;
        // Telemetry API 1.01 (ETS2 schema 1.14, ATS 1.01); older games run without.
        ctx.subscribe_event_optional(TelemetryEventKind::Gameplay)?;

        // Channels present since schema 1.00 in both games: required.
        ctx.subscribe(t::SPEED)?;
        ctx.subscribe(t::ENGINE_RPM)?;
        ctx.subscribe(t::ENGINE_GEAR)?;
        ctx.subscribe(t::INPUT_STEERING)?;
        ctx.subscribe(t::INPUT_THROTTLE)?;
        ctx.subscribe(t::INPUT_BRAKE)?;
        ctx.subscribe(t::INPUT_CLUTCH)?;
        ctx.subscribe(t::EFFECTIVE_STEERING)?;
        ctx.subscribe(t::EFFECTIVE_THROTTLE)?;
        ctx.subscribe(t::EFFECTIVE_BRAKE)?;
        ctx.subscribe(t::EFFECTIVE_CLUTCH)?;
        ctx.subscribe(t::CRUISE_CONTROL)?;
        ctx.subscribe(t::PARKING_BRAKE)?;
        ctx.subscribe(t::MOTOR_BRAKE)?;
        ctx.subscribe(t::RETARDER_LEVEL)?;
        ctx.subscribe(t::FUEL)?;
        ctx.subscribe(t::FUEL_WARNING)?;
        ctx.subscribe(t::FUEL_AVERAGE_CONSUMPTION)?;
        ctx.subscribe(t::LBLINKER)?;
        ctx.subscribe(t::RBLINKER)?;
        ctx.subscribe(t::LIGHT_PARKING)?;
        ctx.subscribe(t::LIGHT_LOW_BEAM)?;
        ctx.subscribe(t::LIGHT_HIGH_BEAM)?;
        ctx.subscribe(t::LIGHT_AUX_FRONT)?;
        ctx.subscribe(t::LIGHT_AUX_ROOF)?;
        ctx.subscribe(t::LIGHT_BEACON)?;
        ctx.subscribe(t::LIGHT_BRAKE)?;
        ctx.subscribe(t::LIGHT_REVERSE)?;
        ctx.subscribe(t::ENGINE_ENABLED)?;
        ctx.subscribe(t::ELECTRIC_ENABLED)?;
        ctx.subscribe(t::WIPERS)?;
        ctx.subscribe(t::BRAKE_AIR_PRESSURE_WARNING)?;
        ctx.subscribe(t::OIL_PRESSURE_WARNING)?;
        ctx.subscribe(t::WATER_TEMPERATURE_WARNING)?;
        ctx.subscribe(t::BATTERY_VOLTAGE_WARNING)?;
        ctx.subscribe(t::WORLD_PLACEMENT)?;

        // Version-gated channels: optional (skipped on older schemas / ATS).
        ctx.subscribe_optional(t::DISPLAYED_GEAR)?; // ETS2 1.11
        ctx.subscribe_optional(t::HAZARD_WARNING)?; // ETS2 1.17
        ctx.subscribe_optional(t::LIGHT_LBLINKER)?; // ETS2 1.04
        ctx.subscribe_optional(t::LIGHT_RBLINKER)?; // ETS2 1.04
        ctx.subscribe_optional(t::FUEL_RANGE)?; // ETS2 1.12
        ctx.subscribe_optional(t::ADBLUE_WARNING)?; // ETS2-only 1.12
        ctx.subscribe_optional(t::BRAKE_AIR_PRESSURE_EMERGENCY)?; // ETS2 1.01
        ctx.subscribe_optional(t::DIFFERENTIAL_LOCK)?; // ETS2 1.17
        ctx.subscribe_optional(t::LIFT_AXLE)?; // ETS2 1.17; ATS 1.04
        ctx.subscribe_optional(t::LIFT_AXLE_INDICATOR)?;
        ctx.subscribe_optional(t::TRAILER_LIFT_AXLE)?;
        ctx.subscribe_optional(t::TRAILER_LIFT_AXLE_INDICATOR)?;
        ctx.subscribe_optional(t::NAVIGATION_SPEED_LIMIT)?; // ETS2 1.12
        ctx.subscribe_optional(t::NAVIGATION_DISTANCE)?; // ETS2 1.12; ATS 1.00
        ctx.subscribe_optional(t::NAVIGATION_TIME)?; // ETS2 1.12; ATS 1.00
        ctx.subscribe_optional(c::LOCAL_SCALE)?; // defaults to 1 on 1:1 maps that omit it
        // NO_VALUE: also called when the game stops providing a value, so "no
        // value" (fatigue off) cannot look like "0 minutes left".
        ctx.subscribe_optional_with_flags(c::NEXT_REST_STOP, ChannelFlags::NO_VALUE)?; // ETS2 1.09; ATS 1.00
        ctx.subscribe_optional_with_flags(ext::MANDATORY_BREAK, ChannelFlags::NO_VALUE)?; // ETS2 1.21; ATS 1.08
        ctx.subscribe_optional_with_flags(ext::BUS_SATISFACTION, ChannelFlags::NO_VALUE)?; // ETS2 1.20
        ctx.subscribe_optional_with_flags(c::MULTIPLAYER_TIME_OFFSET, ChannelFlags::NO_VALUE)?; // ETS2 1.18; ATS 1.05
        ctx.subscribe_optional(c::GAME_TIME)?; // ETS2 1.09; ATS 1.00

        // Settings file next to the plugin; created with defaults on the first start.
        let loaded = settings::load_or_create(settings::default_path());
        for w in &loaded.warnings {
            ctx.warning(format_args!("{LOG_PREFIX} {w}"));
        }
        let path_text = loaded.path.as_ref().map_or_else(|| "(none)".to_owned(), |p| p.display().to_string());
        if loaded.created {
            ctx.message(format_args!("{LOG_PREFIX} created settings file {path_text}"));
        } else {
            ctx.message(format_args!("{LOG_PREFIX} settings: {path_text}"));
        }
        let settings = loaded.settings;
        self.limits = limits(&settings.tracking, game_kind);
        self.snap.over.set_limits(&self.limits, false);

        if settings.tracking.trukari {
            match tracking::start(meta.clone(), self.snap) {
                Ok(link) => self.tracking = Some(link),
                Err(e) => ctx.error(format_args!("{LOG_PREFIX} could not start the Trukari connection ({e})")),
            }
        }

        if !settings.udp.enabled {
            ctx.message(format_args!("{LOG_PREFIX} UDP streaming disabled in settings"));
            return Ok(());
        }
        // Never fail game start because of networking: log and run without UDP.
        let config = Config::from_settings(&settings.udp);
        for w in &config.warnings {
            ctx.warning(format_args!("{LOG_PREFIX} {w}"));
        }
        let game_ver = meta.game_ver.clone();
        match worker::start(&config, meta, self.snap) {
            Ok(link) => {
                ctx.message(format_args!(
                    "{LOG_PREFIX} v{} streaming JSON to {} at {} Hz (game: {game_name}, schema {game_ver}, local ports {:?})",
                    env!("CARGO_PKG_VERSION"),
                    config.targets_text(),
                    config.hz,
                    link.local_addrs.iter().map(|a| a.port()).collect::<Vec<_>>(),
                ));
                ctx.message(format_args!("{LOG_PREFIX} capabilities: {caps:?}"));
                self.link = Some(link);
            }
            Err(e) => {
                ctx.error(format_args!(
                    "{LOG_PREFIX} could not start UDP worker ({e}); telemetry streaming disabled"
                ));
            }
        }
        Ok(())
    }

    fn channel(&mut self, _ctx: &mut PluginContext<'_>, update: ChannelUpdate<'_>) {
        let s = &mut self.snap;
        if update.is(t::WORLD_PLACEMENT) {
            if let Some(p) = update.value(t::WORLD_PLACEMENT) {
                s.pos_x = p.position.x;
                s.pos_y = p.position.y;
                s.pos_z = p.position.z;
                s.pos_heading = p.orientation.heading;
                s.pos_pitch = p.orientation.pitch;
                s.pos_roll = p.orientation.roll;
            }
            return;
        }
        macro_rules! route_optional {
            ($($channel:expr => $field:ident),* $(,)?) => {
                $(
                    if update.is($channel) {
                        s.$field = update.value($channel);
                        return;
                    }
                )*
            };
        }
        route_optional! {
            c::NEXT_REST_STOP => rest_stop_min,
            c::MULTIPLAYER_TIME_OFFSET => mp_offset_min,
            ext::MANDATORY_BREAK => mandatory_break_min,
            ext::BUS_SATISFACTION => bus_satisfaction,
        }
        // Each arm decodes with the channel's own typed descriptor, so a field
        // whose Rust type differs from the SDK type fails to compile.
        macro_rules! route {
            ($($channel:expr => $field:ident),* $(,)?) => {
                $(
                    if update.is($channel) {
                        if let Some(v) = update.value($channel) {
                            s.$field = v;
                        }
                        return;
                    }
                )*
            };
        }
        route! {
            t::SPEED => speed_ms,
            t::ENGINE_RPM => engine_rpm,
            t::ENGINE_GEAR => engine_gear,
            t::DISPLAYED_GEAR => displayed_gear,
            t::INPUT_STEERING => input_steering,
            t::INPUT_THROTTLE => input_throttle,
            t::INPUT_BRAKE => input_brake,
            t::INPUT_CLUTCH => input_clutch,
            t::EFFECTIVE_STEERING => effective_steering,
            t::EFFECTIVE_THROTTLE => effective_throttle,
            t::EFFECTIVE_BRAKE => effective_brake,
            t::EFFECTIVE_CLUTCH => effective_clutch,
            t::CRUISE_CONTROL => cruise_ms,
            t::PARKING_BRAKE => parking_brake,
            t::MOTOR_BRAKE => motor_brake,
            t::RETARDER_LEVEL => retarder_level,
            t::FUEL => fuel_l,
            t::FUEL_WARNING => fuel_warning,
            t::FUEL_AVERAGE_CONSUMPTION => fuel_avg_l_per_km,
            t::FUEL_RANGE => fuel_range_km,
            t::LBLINKER => lblinker,
            t::RBLINKER => rblinker,
            t::HAZARD_WARNING => hazard,
            t::LIGHT_LBLINKER => lblinker_lamp,
            t::LIGHT_RBLINKER => rblinker_lamp,
            t::LIGHT_PARKING => light_parking,
            t::LIGHT_LOW_BEAM => light_low_beam,
            t::LIGHT_HIGH_BEAM => light_high_beam,
            t::LIGHT_AUX_FRONT => light_aux_front,
            t::LIGHT_AUX_ROOF => light_aux_roof,
            t::LIGHT_BEACON => light_beacon,
            t::LIGHT_BRAKE => light_brake,
            t::LIGHT_REVERSE => light_reverse,
            t::ENGINE_ENABLED => engine_on,
            t::ELECTRIC_ENABLED => electric_on,
            t::WIPERS => wipers,
            t::DIFFERENTIAL_LOCK => diff_lock,
            t::LIFT_AXLE => lift_axle,
            t::LIFT_AXLE_INDICATOR => lift_axle_indicator,
            t::TRAILER_LIFT_AXLE => trailer_lift_axle,
            t::TRAILER_LIFT_AXLE_INDICATOR => trailer_lift_axle_indicator,
            t::BRAKE_AIR_PRESSURE_WARNING => warn_air,
            t::BRAKE_AIR_PRESSURE_EMERGENCY => warn_air_emergency,
            t::OIL_PRESSURE_WARNING => warn_oil,
            t::WATER_TEMPERATURE_WARNING => warn_water,
            t::BATTERY_VOLTAGE_WARNING => warn_battery,
            t::ADBLUE_WARNING => warn_adblue,
            t::NAVIGATION_SPEED_LIMIT => nav_speed_limit_ms,
            t::NAVIGATION_DISTANCE => navigation_distance_m,
            t::NAVIGATION_TIME => navigation_time_s,
            c::LOCAL_SCALE => local_scale,
            c::GAME_TIME => game_time_min,
        }
    }

    fn event(&mut self, ctx: &mut PluginContext<'_>, event: TelemetryEvent<'_>) {
        match event {
            TelemetryEvent::FrameStart(frame) => {
                // This clock stands still while the simulation is paused.
                self.step_us = self.clock.step(frame.paused_simulation_time(), frame.timer_restarted());
            }
            TelemetryEvent::FrameEnd => {
                let step = std::mem::take(&mut self.step_us);
                if let Some(link) = &self.tracking {
                    if let Some(limits) = link.take_limits() {
                        self.limits = limits;
                    }
                    if let Some(line) = link.take_log() {
                        ctx.message(format_args!("{LOG_PREFIX} {line}"));
                    }
                }
                let car = self.snap.job_present && self.snap.job.kind == JobKind::Car;
                self.snap.over.set_limits(&self.limits, car);
                if self.snap.truck_present && !self.snap.paused {
                    self.snap.over.update(self.snap.speed_ms, step);
                }
                if let Some(message) = panics::take() {
                    ctx.error(format_args!("{LOG_PREFIX} caught an internal error, the game is not affected: {message}"));
                }
                self.publish();
            }
            TelemetryEvent::Paused => {
                self.snap.paused = true;
                self.publish();
            }
            TelemetryEvent::Started => {
                self.snap.paused = false;
                self.publish();
            }
            TelemetryEvent::Configuration(cfg) if cfg.is(ids::TRUCK) => {
                // An empty truck configuration means "no truck" (menu, profile
                // switch). Values then go to safe defaults on the wire.
                if cfg.has_attributes() {
                    let s = &mut self.snap;
                    s.truck_present = true;
                    s.fuel_capacity_l = cfg.get(attr::FUEL_CAPACITY).unwrap_or(0.0);
                    s.retarder_steps = cfg.get(attr::RETARDER_STEP_COUNT).unwrap_or(0);
                    s.forward_gears = cfg.get(attr::FORWARD_GEAR_COUNT).unwrap_or(0);
                    s.reverse_gears = cfg.get(attr::REVERSE_GEAR_COUNT).unwrap_or(0);
                    s.rpm_limit = cfg.get(attr::RPM_LIMIT).unwrap_or(0.0);
                } else {
                    self.snap.truck_present = false;
                }
                self.publish();
            }
            TelemetryEvent::Configuration(cfg) if cfg.is(ids::JOB) => self.job(cfg, JobKind::Freight),
            TelemetryEvent::Configuration(cfg) if cfg.is(ext::CONFIG_CAR_JOB) => self.job(cfg, JobKind::Car),
            TelemetryEvent::Configuration(cfg) if cfg.is(ext::CONFIG_BUS_JOB) => {
                self.bus(cfg);
            }
            TelemetryEvent::Gameplay(e) => {
                let game_time = self.snap.caps.game_time.then_some(self.snap.game_time_min);
                let event = self.snap.events.push(event_kind(e), worker::unix_ms(), game_time);
                self.record(Record::Event { event });
                self.publish();
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut PluginContext<'_>) {
        if let Some(link) = self.tracking.take() {
            let joined = link.shutdown();
            ctx.message(format_args!("{LOG_PREFIX} Trukari connection stopped, worker joined: {joined}"));
        }
        if let Some(link) = self.link.take() {
            let r = link.shutdown();
            ctx.message(format_args!(
                "{LOG_PREFIX} stopped: {} datagrams sent, {} send errors, {} oversize, worker joined: {}",
                r.sent, r.send_errors, r.oversize, r.joined
            ));
        }
    }
}
