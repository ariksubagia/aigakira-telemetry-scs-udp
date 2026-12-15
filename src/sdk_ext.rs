#![forbid(unsafe_code)]
//! Descriptors from the official SCS Telemetry SDK 1.17 headers that
//! `scs-sdk` 0.1.1 (SDK 1.14) does not have yet. Names, types and schema
//! versions are copied from `scssdk_telemetry_common_*.h`,
//! `scssdk_telemetry_job_common_channels.h`, `scssdk_telemetry_eut2.h` and
//! `scssdk_telemetry_ats.h`.

use scs_sdk_plugin::sdk::{
    Attribute, Channel, ConfigurationId, GameSchemaAvailability, GameSchemaVersion, GameplayEventId, StringValue,
};

/// ETS2 1.20: bus job configuration, events and channel.
const BUS: GameSchemaAvailability = GameSchemaAvailability::new(Some(GameSchemaVersion::new(1, 20)), None);
/// ETS2 1.22: income, planned distance and market in the bus job configuration.
const BUS_MARKET: GameSchemaAvailability = GameSchemaAvailability::new(Some(GameSchemaVersion::new(1, 22)), None);
/// ATS 1.07: car job configuration and events.
const CAR: GameSchemaAvailability = GameSchemaAvailability::new(None, Some(GameSchemaVersion::new(1, 7)));
/// Declared in ETS2 1.19 / ATS 1.06, but only really provided from these on.
const BREAK: GameSchemaAvailability =
    GameSchemaAvailability::new(Some(GameSchemaVersion::new(1, 21)), Some(GameSchemaVersion::new(1, 8)));

pub const MANDATORY_BREAK: Channel<i32> = Channel::new(c"mandatory.break", BREAK);
pub const BUS_SATISFACTION: Channel<f32> = Channel::new(c"bus_job.average_satisfaction", BUS);

pub const CONFIG_BUS_JOB: ConfigurationId = ConfigurationId::new(c"bus_job", BUS);
pub const CONFIG_CAR_JOB: ConfigurationId = ConfigurationId::new(c"car_job", CAR);

pub const BUS_JOB_COMPLETED: GameplayEventId = GameplayEventId::new(c"bus_job.completed", BUS);
pub const BUS_JOB_CANCELLED: GameplayEventId = GameplayEventId::new(c"bus_job.cancelled", BUS);
pub const CAR_JOB_DELIVERED: GameplayEventId = GameplayEventId::new(c"car_job.delivered", CAR);
pub const CAR_JOB_CANCELLED: GameplayEventId = GameplayEventId::new(c"car_job.cancelled", CAR);

pub const PASSENGER_SATISFACTION: Attribute<f32> = Attribute::new(c"passenger.satisfaction", BUS);
pub const VEHICLE_DAMAGE: Attribute<f32> = Attribute::new(c"vehicle.damage", CAR);

pub const CAR_JOB_MARKET: Attribute<StringValue> = Attribute::new(c"car_job.market", CAR);
pub const PRIO_CARGO: Attribute<bool> = Attribute::new(c"customer.prio.cargo", CAR);
pub const PRIO_TIME: Attribute<bool> = Attribute::new(c"customer.prio.time", CAR);
pub const PRIO_VEHICLE: Attribute<bool> = Attribute::new(c"customer.prio.vehicle", CAR);
pub const BUS_JOB_MARKET: Attribute<StringValue> = Attribute::new(c"bus_job.market", BUS_MARKET);
pub const BUS_STAGES_COUNT: Attribute<u32> = Attribute::new(c"bus.stages.count", BUS);
pub const BUS_STAGES_CURRENT: Attribute<u32> = Attribute::new(c"bus.stages.current", BUS);

// One value per stage; index = stage number.
pub const SOURCE_STOP_ID: Attribute<StringValue> = Attribute::indexed(c"source_stop.id", BUS);
pub const SOURCE_STOP_NAME: Attribute<StringValue> = Attribute::indexed(c"source_stop.name", BUS);
pub const DESTINATION_STOP_ID: Attribute<StringValue> = Attribute::indexed(c"destination_stop.id", BUS);
pub const DESTINATION_STOP_NAME: Attribute<StringValue> = Attribute::indexed(c"destination_stop.name", BUS);
pub const DEPARTURE_PLANNED: Attribute<u32> = Attribute::indexed(c"source_stop.departure_time.planned", BUS);
pub const DEPARTURE_ACTUAL: Attribute<u32> = Attribute::indexed(c"source_stop.departure_time.actual", BUS);
pub const ARRIVAL_PLANNED: Attribute<u32> = Attribute::indexed(c"destination_stop.arrival_time.planned", BUS);
pub const ARRIVAL_ACTUAL: Attribute<u32> = Attribute::indexed(c"destination_stop.arrival_time.actual", BUS);
pub const PASSENGERS_IN: Attribute<u32> = Attribute::indexed(c"source_stop.entering_passengers.planned", BUS);
pub const PASSENGERS_OUT: Attribute<u32> = Attribute::indexed(c"destination_stop.leaving_passengers.planned", BUS);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_follow_the_sdk_headers() {
        assert_eq!(BUS_SATISFACTION.availability().available_since_ats(), None);
        assert_eq!(CONFIG_CAR_JOB.availability().available_since_ets2(), None);
        assert_eq!(MANDATORY_BREAK.availability().available_since_ats(), Some(GameSchemaVersion::new(1, 8)));
        assert!(SOURCE_STOP_ID.is_indexed() && !BUS_STAGES_COUNT.is_indexed());
    }
}
