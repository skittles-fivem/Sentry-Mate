//! Which decoded signals make each value of a [`model::Sample`], best first (the first with a value wins), as Sentry
//! Six Manager picks them (`server/canNow.js` STATS, `web/carCalc.js`), and how each is read: its DBC unit, the values
//! its DBC names "not available", and its value names (gear, charger type).
//!
//! The table is resolved once per DBC set ([`table`]): a signal the set doesn't have is simply not there, so the Model
//! 3/Y set and the legacy Model S/X set share one list.

use crate::units::{Conv, Quantity, conversion};
use model::{ChargeKind, Gear};
use std::collections::HashMap;
use std::sync::OnceLock;

/// A value of the sample (some are worked out from two: battery power, battery temperature).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    Speed,
    Gear,
    Odometer,
    Soc,
    SocBms,
    Range,
    IdealRange,
    EnergyRemaining,
    FullPack,
    EnergyBuffer,
    EnergyToCharge,
    BattVolts,
    BattAmps,
    BrickTempMax,
    BrickTempMin,
    BattTemp,
    OutsideTemp,
    InsideTemp,
    Charging,
    ChargerType,
    ChargerPower,
    AcVolts,
    AcAmps,
    AcPower,
    DcVolts,
    DcAmps,
    DcStale,
    TotalCharge,
    TotalDischarge,
    LvVolts,
    Tire0,
    Tire1,
    Tire2,
    Tire3,
    Lat,
    Lon,
    Accuracy,
    Elevation,
    // the less frequent values ([`model::SampleExtra`])
    Paint,
    Wheels,
    Spoiler,
    Roof,
    RightHand,
    Heading,
    Sentry,
    Service,
    ServicePlus,
    Display,
    KeepClimate,
    DoorFl,
    DoorFr,
    DoorRl,
    DoorRr,
    Trunk,
    Frunk,
    UserPresent,
    Hvac,
    PrecondBattery,
    BatteryHeating,
    UsableSoc,
    Cable,
    ChargeDoor,
    ChargeStatus,
    ChargeLimit,
    ChargeRequest,
    PhaseA,
    PhaseB,
    PhaseC,
    GridConfig,
    PilotLimit,
    CableLimit,
    CarLimit,
    TimeToFull,
    TpmsWarning,
    TireRecFront,
    TireRecRear,
    TireLoc0,
    TireLoc1,
    TireLoc2,
    TireLoc3,
    EnergyAtDest,
    Navigating,
    Ota,
    BmsState,
    BmsHvState,
    KeepWarm,
    PtcLeft,
    PtcRight,
    PtcVolts,
    HeatingActive,
    WasteHeat,
    AccessoryPower,
    PowerState,
    ParkBrake,
    BattInletTemp,
    PtInletTemp,
    RearMotorPower,
    FrontMotorPower,
    RearMotorTemp,
    FrontMotorTemp,
    LvDcdcAmps,
    LvDcdcVolts,
    LvBattAmps,
    SetSpeed,
    SpeedLimit,
    RearMagnetTemp,
    FrontMagnetTemp,
    RearInverterTemp,
    FrontInverterTemp,
    ChargePin1,
    ChargePin2,
    ChargePin3,
    SetpointLeft,
    SetpointRight,
    TireTemp0,
    TireTemp1,
    TireTemp2,
    TireTemp3,
    TireVolt0,
    TireVolt1,
    TireVolt2,
    TireVolt3,
    TowMode,
    Trailer,
    TailLights,
    TurnLeft,
    TurnRight,
    DistanceMiles,
}

pub(crate) const FIELDS: usize = Field::DistanceMiles as usize + 1;

/// How a signal's value is read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    /// A measurement, converted to Sentry Mate's unit and kept when it is within these bounds (a value outside is the
    /// car saying it doesn't know).
    Number(Quantity, f64, f64),
    /// The gear, by the signal's value names (`DI_GEAR_P` ...).
    Gear,
    /// A charge status: charging when the value is this one.
    ChargingWhen(f64),
    /// Which charger is plugged in, by the value names (`DC_CHARGER_PRESENT`, `AC_CHARGER_PRESENT`).
    ChargerType,
    /// A 0/1 flag (any other value: not available).
    Flag,
    /// A state, by its value names, as this rule reads them: each name gives a code, or says "not available".
    Named(Names),
    /// A car configuration word (0x7FF): the raw value is kept, and its value name (lower case) is the text. Held
    /// for [`crate::SampleParams::config_hold_ms`] (the car sends it rarely). Needs value names in the DBC.
    Config,
}

impl Kind {
    /// Part of the car's configuration (0x7FF): held for [`crate::SampleParams::config_hold_ms`].
    pub fn is_config(self) -> bool {
        matches!(self, Config | Named(Names::Side))
    }
}

/// How the value names of a [`Kind::Named`] state read: the code each name gives (`None`: not available).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Names {
    /// A door, trunk or frunk latch: `LATCH_CLOSED` 0; `LATCH_OPENED`, `_OPENING`, `_AJAR`, `_CLOSING` 1 (open, or
    /// moving); `_SNA`, `_DEFAULT`, `_FAULT`, `_TIMEOUT` not available.
    Latch,
    /// The power liftgate (`PLG_STATE_*`): `CLOSED` 0; open or moving (`OPENING`, `CLOSING`, `BACKOFF`,
    /// `LATCH_OPENING`, `LATCH_CLOSING`, `LATCH_EXIT`, `LATCH_ENTRY`, `END_OF_TRAVEL`) 1; `INIT`, `OFF`,
    /// `NOT_INSTALLED`, `UNKNOWN` not available.
    Liftgate,
    /// The HVAC power state: `OFF` 0, `ON` 1, `PRECONDITION` 2, `OVERHEAT_PROTECT*` 3 (the fan runs).
    Hvac,
    /// Keep climate on: `*_OFF` 0, `*_ON` 1, `*_DOG` 2, `*_PARTY` 3 (camp), as [`KEEP_CLIMATE`].
    KeepClimate,
    /// The BMS charge status, as [`CHARGE_STATUS`].
    ChargeStatus,
    /// The charge cable: `*_NOT_CONNECTED` 0, `*_CONNECTED` 1.
    Cable,
    /// Which side the steering wheel is: `LEFT` 0, `RIGHT` 1.
    Side,
    /// An electric parking brake caliper (`EPB*unitStatus`): `ParkEngaged` 1, `DriveReleased` 0; `Engaging`,
    /// `Disengaging` (on the move) and the rest not available.
    Epb,
    /// The car's power state (`VEHICLE_POWER_STATE_*`): `OFF` 0, `CONDITIONING` 1, `ACCESSORY` 2, `DRIVE` 3, as
    /// [`POWER_STATE`].
    PowerState,
    /// A lamp (`LIGHT_*`): `OFF` 0, `ON` 1; `FAULT` and `SNA` not available.
    Lamp,
    /// A turn signal asked for (`TURN_SIGNAL_*`): `OFF` 0; `ACTIVE_LOW` and `ACTIVE_HIGH`, which take turns as it
    /// blinks, 1.
    Blinker,
    /// A trailer's wiring (`TRAILER_LIGHT_DETECTION_*`): `NOT_DETECTED` 0, `DETECTED` 1, `FAULT` 2, as [`TRAILER`].
    Trailer,
}

/// The words of [`Names::KeepClimate`] codes.
pub(crate) const KEEP_CLIMATE: [&str; 4] = ["off", "on", "dog", "camp"];
/// The words of [`Names::PowerState`] codes.
pub(crate) const POWER_STATE: [&str; 4] = ["off", "conditioning", "accessory", "drive"];
/// The words of [`Names::Trailer`] codes.
pub(crate) const TRAILER: [&str; 3] = ["not_connected", "connected", "fault"];
/// The words of [`Names::ChargeStatus`] codes.
pub(crate) const CHARGE_STATUS: [&str; 6] =
    ["disconnected", "no_power", "about_to_charge", "charging", "complete", "stopped"];

use Field as F;
use Kind::{ChargerType, ChargingWhen, Config, Flag, Named, Number};
use Quantity as Q;

/// Every signal used, by field, best first. Sources: Sentry Six Manager's STATS and carCalc lists; the rest looked up
/// in `crates/dbc/files` (see each comment).
pub(crate) const WANTED: &[(Field, &str, Kind)] = &[
    // km/h in both sets (the legacy set's DI_vehicleSpeed is in kph too); the GPS speed only when the inverter's is
    // missing. A raw 0 of the inverter's is -40 km/h (nothing written yet), no speed of a car: the range starts above
    // it. So do the temperatures' whose raw 0 is -40 °C, the lifetime energies and the odometer: a car sends them empty
    // as it wakes up
    (F::Speed, "DI_vehicleSpeed", Number(Q::Speed, -39.0, 400.0)),
    (F::Speed, "DI_vehicleSpeed_116", Number(Q::Speed, -39.0, 400.0)),
    (F::Speed, "DI_vehicleSpeed_118", Number(Q::Speed, -39.0, 400.0)),
    (F::Speed, "UI_gpsVehicleSpeed", Number(Q::Speed, -50.0, 400.0)),
    (F::Gear, "DI_gear", Kind::Gear),
    (F::Gear, "DI_gear_116", Kind::Gear),
    (F::Gear, "DI_gear_118", Kind::Gear),
    // UI_odometer is km (0.1 km), Odometer3B6 km (0.001), the legacy Odometer5D8 miles; no car reads past
    // 2,000,000 km (Odometer3B6 with every bit set, its "not available", reads 4,294,967 km)
    (F::Odometer, "UI_odometer", Number(Q::Distance, 0.001, MAX_ODOMETER_KM)),
    (F::Odometer, "Odometer3B6", Number(Q::Distance, 0.001, MAX_ODOMETER_KM)),
    (F::Odometer, "Odometer5D8", Number(Q::Distance, 0.001, MAX_ODOMETER_KM)),
    // the BMS's UI SOC: SOCUI292 (0x292, 10|10@1+ x 0.1) on a Model 3/Y, SOCUI302 on a legacy S/X; the screen's
    // battery % where the car sends no UI_uSOE (`UsableSoc`, which the sample builder puts first). UI_SOC (0x33A) is
    // not used: on a 2022 Model Y it reads a constant 71 % across a charge while energy
    // and range rise. SOCave292 stays the BMS's own figure (`soc_bms`), which the battery health test reads
    (F::Soc, "SOCUI292", Number(Q::Percent, 0.0, 101.0)),
    (F::Soc, "SOCUI302", Number(Q::Percent, 0.0, 100.0)),
    (F::SocBms, "SOCave292", Number(Q::Percent, 0.0, 101.0)),
    (F::SocBms, "SOCUI292", Number(Q::Percent, 0.0, 101.0)),
    // miles in every file. The ideal range is the legacy set's alone: the Model 3/Y set's UI_idealRange (0x33A,
    // 16|10) is no range on the cars checked (it counts up and wraps round, whatever the pack does, and at times sits
    // close enough to the rated range to pass for one), so a Model 3/Y's ideal range comes from an API input or is
    // not known
    (F::Range, "UI_Range", Number(Q::Distance, 0.0, 1600.0)),
    (F::Range, "RatedRange338", Number(Q::Distance, 0.0, 1600.0)),
    (F::IdealRange, "IdealRange338", Number(Q::Distance, 0.0, 1600.0)),
    (F::EnergyRemaining, "BMS_nominalEnergyRemaining", Number(Q::Energy, 0.0, 250.0)),
    (F::EnergyRemaining, "BMS_expectedEnergyRemaining", Number(Q::Energy, 0.0, 250.0)),
    // 0x352 (override.dbc's paged layout: page 0 the full pack, page 1 the buffer); only to check the screen's % and
    // work one out where it does not follow the pack's energy (see the sample builder)
    (F::FullPack, "BMS_nominalFullPackEnergy", Number(Q::Energy, 10.0, 250.0)),
    (F::EnergyBuffer, "BMS_energyBuffer", Number(Q::Energy, 0.0, 25.0)),
    // 0x352 page 1: what the pack still takes to the car's charge limit (the Now's charge block)
    (F::EnergyToCharge, "BMS_energyToChargeComplete", Number(Q::Energy, 0.0, 250.0)),
    // (0x132 with every bit set, not available, reads 655.35 V)
    (F::BattVolts, "BattVoltage132", Number(Q::Voltage, 0.0, 655.0)),
    (F::BattVolts, "BattVoltage102", Number(Q::Voltage, 0.0, 1000.0)),
    // positive while the pack gives power (carCalc's sign notes, checked against TotalDischargeKWh3D2)
    (F::BattAmps, "SmoothBattCurrent132", Number(Q::Current, -3000.0, 3000.0)),
    (F::BattAmps, "RawBattCurrent132", Number(Q::Current, -3000.0, 3000.0)),
    (F::BrickTempMax, "BattBrickTempMax332", Number(Q::Temperature, -39.0, 150.0)),
    (F::BrickTempMin, "BattBrickTempMin332", Number(Q::Temperature, -39.0, 150.0)),
    (F::BattTemp, "BattTemp102", Number(Q::Temperature, -60.0, 150.0)),
    (F::OutsideTemp, "VCFRONT_tempAmbientFiltered", Number(Q::Temperature, -60.0, 100.0)),
    (F::OutsideTemp, "VCFRONT_tempAmbient", Number(Q::Temperature, -60.0, 100.0)),
    (F::OutsideTemp, "VCRIGHT_tempAmbientRaw", Number(Q::Temperature, -60.0, 100.0)),
    (F::InsideTemp, "VCRIGHT_hvacCabinTempEst", Number(Q::Temperature, -39.0, 150.0)),
    // carCalc's CHARGE list: BMS_CHARGING, CP_CHARGE_ENABLED, PCS_CHARGE_ENABLED; the first one there decides
    (F::Charging, "BMS_uiChargeStatus", ChargingWhen(3.0)),
    (F::Charging, "CP_hvChargeStatus_13D", ChargingWhen(5.0)),
    (F::Charging, "CP_hvChargeStatus_23D", ChargingWhen(5.0)),
    (F::Charging, "PCS_hvChargeStatus", ChargingWhen(2.0)),
    // AC or DC: CP_evseChargeType (0x13D CP_chargeStatus) is the charge port's own word on what is plugged in:
    // NO_CHARGER_PRESENT, DC_CHARGER_PRESENT or AC_CHARGER_PRESENT. It is in the same message as the charge status
    // read above, and it said AC_CHARGER_PRESENT on a Model Y plugged into an AC charger. CP_evseChargeType_UI (0x21D)
    // is its copy for the screen. Not used: CP_type (the inlet's standard: US Tesla, IEC, GB, CCS; it names the
    // socket, not the current), CP_acChargeState (AC only), BMS_fcContactorRequest (a request for the fast-charge
    // contactors, not a state). When neither type signal is there, the sample builder falls back on what flows: a
    // DC charger's own output (0x29D) means DC, current on the AC line (0x264) AC
    (F::ChargerType, "CP_evseChargeType", ChargerType),
    (F::ChargerType, "CP_evseChargeType_UI", ChargerType),
    // the legacy set's charger power, W
    (F::ChargerPower, "ChargerPower222", Number(Q::Power, 0.0, 500.0)),
    // the AC line into the onboard charger (0x264), the legacy charger's voltage
    (F::AcVolts, "ChargeLineVoltage264", Number(Q::Voltage, 0.0, 600.0)),
    (F::AcVolts, "ChargerVoltage28C", Number(Q::Voltage, 0.0, 600.0)),
    (F::AcAmps, "ChargeLineCurrent264", Number(Q::Current, 0.0, 200.0)),
    // the same line's power, all phases together (the voltage and the current are one phase's)
    (F::AcPower, "ChargeLinePower264", Number(Q::Power, 0.0, 100.0)),
    // what a DC fast charger says it gives (0x29D), as carCalc's DC charger power reads it
    (F::DcVolts, "CP_evseOutputDcVoltage", Number(Q::Voltage, 0.0, 1000.0)),
    (F::DcAmps, "CP_evseOutputDcCurrent", Number(Q::Current, -1500.0, 1500.0)),
    (F::DcStale, "CP_evseOutputDcCurrentStale", Number(Q::Plain, 0.0, 1.0)),
    (F::TotalCharge, "TotalChargeKWh3D2", Number(Q::Energy, 0.001, 1.0e7)),
    (F::TotalDischarge, "TotalDischargeKWh3D2", Number(Q::Energy, 0.001, 1.0e7)),
    (F::LvVolts, "v12vBattVoltage261", Number(Q::Voltage, 0.0, 30.0)),
    // bar in both files (0.025 bar steps; 255 = not available, past the DBC's range). 0x219's four are the car's
    // slots (which wheel each is: VCSEC_TPMSLocation0-3), 0x31F's name the wheels; the sample builder reads each
    // group whole (`SampleBuilder::tyres`), never one slot from each
    (F::Tire0, "VCSEC_TPMSPressure0", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire0, "TPMSFLpressure31F", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire1, "VCSEC_TPMSPressure1", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire1, "TPMSFRpressure31F", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire2, "VCSEC_TPMSPressure2", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire2, "TPMSRLpressure31F", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire3, "VCSEC_TPMSPressure3", Number(Q::Pressure, 0.0, 6.36)),
    (F::Tire3, "TPMSRRpressure31F", Number(Q::Pressure, 0.0, 6.36)),
    // 0x04F (the car's, or the Screenmate's own receiver on its internal bus); the legacy set's MCU_locationStatus.
    // Accuracy tops out at 25.2 m: 25.4 (all bits set) is "no fix"
    (F::Lat, "GPSLatitude04F", Number(Q::Angle, -90.0, 90.0)),
    (F::Lat, "MCU_latitude", Number(Q::Angle, -90.0, 90.0)),
    (F::Lon, "GPSLongitude04F", Number(Q::Angle, -180.0, 180.0)),
    (F::Lon, "MCU_longitude", Number(Q::Angle, -180.0, 180.0)),
    (F::Accuracy, "GPSAccuracy04F", Number(Q::Elevation, 0.0, 25.3)),
    (F::Accuracy, "MCU_gpsAccuracy", Number(Q::Elevation, 0.0, 25.3)),
    // 0x3D8 (m), the legacy set's MCU_elevation (m)
    (F::Elevation, "Elevation3D8", Number(Q::Elevation, -500.0, 9000.0)),
    (F::Elevation, "MCU_elevation", Number(Q::Elevation, -500.0, 9000.0)),
    // --- the less frequent values (model::SampleExtra); all in Model3CAN.dbc unless noted, none in the legacy set
    // unless noted. Car configuration: 0x7FF GTW_carConfig, multiplexed (pages 1, 2, 3)
    (F::Paint, "GTW_exteriorColor", Config),
    (F::Wheels, "GTW_wheelType", Config),
    (F::Spoiler, "GTW_spoilerType", Config),
    (F::Roof, "GTW_roofType", Config),
    (F::RightHand, "GTW_rightHandDrive", Named(Names::Side)),
    // 0x3D9 on the chassis bus, deg (the legacy set has it too, 0x2F8); the 16 bits reach 512
    (F::Heading, "UI_gpsVehicleHeading", Number(Q::Angle, 0.0, 360.0)),
    (F::Sentry, "UIsentryMode284", Flag),
    (F::Service, "UIserviceMode284", Flag),
    (F::ServicePlus, "UIserviceModePlus284", Flag),
    // 0x00C (UI_status), else 0x353 (the older UI_status, with a signal of the same name): a car that sends only one
    // of them still says whether its screen is on
    (F::Display, "UI_displayOn_00C", Flag),
    (F::Display, "UI_displayOn_353", Flag),
    // 0x273 UI_vehicleControl: the screen's "keep accessory power on" (the outlets stay powered while parked)
    (F::AccessoryPower, "UI_accessoryPowerRequest", Flag),
    // the car's power state (off, conditioning, accessory, drive), whatever that setting: the right body
    // controller's 0x225, else the left one's 0x242 (debug signals, both in model3dbc; opendbc's 0x343 copy is left
    // out, its layout not checked here)
    (F::PowerState, "VCRIGHT_vehiclePowerStateDBG", Named(Names::PowerState)),
    (F::PowerState, "VCLEFT_vehiclePowerStateDBG", Named(Names::PowerState)),
    // the parking brake: the rear calipers' own state, left (0x288) else right (0x228). Not used: DI_epbRequest and
    // UI_parkBrakeRequest (requests, not the brake's state)
    (F::ParkBrake, "EPBLunitStatus288", Named(Names::Epb)),
    (F::ParkBrake, "EPBRunitStatus228", Named(Names::Epb)),
    // tow mode: 0x293 UI_chassisControl (vehicle bus), 0 TRAILER_MODE_OFF, 1 TRAILER_MODE_ON; it turns on as a
    // trailer is plugged in and stays on
    (F::TowMode, "UI_trailerMode", Flag),
    // a trailer's wiring plugged in: 0x3E2 VCLEFT_lightStatus, 3 NOT_DETECTED, 2 DETECTED, 1 FAULT, 0 SNA
    (F::Trailer, "VCLEFT_trailerDetected", Named(Names::Trailer)),
    // the lights on: the tail lights' own state in the same message (the right side's 0x3E3 says the same). Not used:
    // 0x3F5's low beam, high beam, fog and daytime light states, which do not fit this layout on a 2022 Model Y (a fog
    // light always on, one side of a pair only)
    (F::TailLights, "VCLEFT_tailLightStatus", Named(Names::Lamp)),
    // the turn signals: 0x3F5 VCFRONT_lighting. The request, which holds between the blinks (the lamps' own states go
    // off with each); both at once are the hazard lights, or the blink of a lock or an unlock
    (F::TurnLeft, "VCFRONT_indicatorLeftRequest", Named(Names::Blinker)),
    (F::TurnRight, "VCFRONT_indicatorRightRequest", Named(Names::Blinker)),
    // 0x321 VCFRONT_sensors (vehicle bus, 1 s): the coolant at the battery's inlet; 1023 is SNA, and raw 0 (-40 °C)
    // is a frame with nothing in it ([`COOLANT_MIN_C`], as the Thermal page reads both)
    (F::BattInletTemp, "VCFRONT_tempCoolantBatInlet", Number(Q::Temperature, COOLANT_MIN_C, 85.0)),
    // the coolant at the powertrain's inlet, the same message; 2047 is SNA
    (F::PtInletTemp, "VCFRONT_tempCoolantPTInlet", Number(Q::Temperature, COOLANT_MIN_C, 200.0)),
    // each drive unit's power, kW (positive driving, negative regenerating), as Sentry Six Manager reads them
    (F::RearMotorPower, "RearPower266", Number(Q::Power, -512.0, 511.5)),
    (F::FrontMotorPower, "FrontPower2E5", Number(Q::Power, -512.0, 511.5)),
    // each drive unit's stator end winding (multiplexed debug pages; raw 255, 215 °C, is no reading), the legacy
    // Model S/X's motor temperature after it
    (F::RearMotorTemp, "DIR_statorEndWindingTemp", Number(Q::Temperature, -40.0, 214.0)),
    (F::RearMotorTemp, "MotorTemp306", Number(Q::Temperature, -40.0, 214.0)),
    (F::FrontMotorTemp, "DIF_statorEndWindingTemp", Number(Q::Temperature, -40.0, 214.0)),
    // the 12 V system: the DC-DC converter's output current and bus voltage, the 12 V battery's own current
    // (positive charging it)
    (F::LvDcdcAmps, "PCS_dcdcLvOutputCurrent", Number(Q::Current, 0.0, 400.0)),
    (F::LvDcdcVolts, "PCS_dcdcLvBusVolt", Number(Q::Voltage, 0.0, 40.0)),
    (F::LvBattAmps, "v12vBattCurrent261", Number(Q::Current, -163.84, 163.835)),
    // the cruise / Autopilot set speed, km/h (4095 is SNA)
    (F::SetSpeed, "DAS_setSpeed", Number(Q::Speed, 0.0, 409.4)),
    // the speed limit in the car's own display units (kph/mph: UI_distanceUnits says which); 0 is UNKNOWN_SNA and
    // 31 (155) NONE
    (F::SpeedLimit, "DAS_fusedSpeedLimit", Number(Q::Plain, 5.0, 150.0)),
    (F::SpeedLimit, "UI_mppSpeedLimit", Number(Q::Plain, 5.0, 150.0)),
    // each drive unit's rotor magnet temperature estimate (multiplexed debug pages 47 of 0x7D5 and 0x757; raw 0, -40
    // °C, is no reading, so the range starts above it) and its inverter's IGBT junction temperature (0x5D5, 0x556;
    // raw 255, 215 °C, is no reading). The Overview's Temperatures card shows each only when the car sends it
    (F::RearMagnetTemp, "DIR_magnetTempEst", Number(Q::Temperature, -39.0, 180.0)),
    (F::FrontMagnetTemp, "DIF_magnetTempEst", Number(Q::Temperature, -39.0, 180.0)),
    (F::RearInverterTemp, "DI_IGBTJunctTemp", Number(Q::Temperature, -40.0, 200.0)),
    (F::FrontInverterTemp, "DIF_IGBTJunctTemp", Number(Q::Temperature, -40.0, 200.0)),
    // the charge port's three pin temperatures (0x75D page 1, sent while charging or with the port door open); raw
    // 255 (150 °C) is no reading, and so is raw 0 (-55 °C, the DBC's floor: no pin is that cold, and a car sends all
    // three at exactly that when it has no reading of them), so the range starts above it ([`CHARGE_PIN_MIN_C`]; raw 1
    // is -54.2 °C)
    (F::ChargePin1, "CP_pinTemperature1", Number(Q::Temperature, CHARGE_PIN_MIN_C, 149.9)),
    (F::ChargePin2, "CP_pinTemperature2", Number(Q::Temperature, CHARGE_PIN_MIN_C, 149.9)),
    (F::ChargePin3, "CP_pinTemperature3", Number(Q::Temperature, CHARGE_PIN_MIN_C, 149.9)),
    // the climate set points (0x2F3): raw 0 is 15 °C ("LO") and raw 26 is 28 °C ("HI"); a raw value past it is no
    // reading
    (F::SetpointLeft, "UI_hvacReqTempSetpointLeft", Number(Q::Temperature, 15.0, 28.0)),
    (F::SetpointRight, "UI_hvacReqTempSetpointRight", Number(Q::Temperature, 15.0, 28.0)),
    // the four tyre sensors' temperatures, 0x219's pages 0-3 (the sensor's wheel is `VCSEC_TPMSLocation`); read with
    // the pressures (`SampleBuilder::tyres`). Raw 0 (-40 °C) and 255 are no reading, and so is anything above 120 °C
    // (no tyre is that hot)
    (F::TireTemp0, "VCSEC_TPMSTemperature0", Number(Q::Temperature, -39.0, 120.0)),
    (F::TireTemp1, "VCSEC_TPMSTemperature1", Number(Q::Temperature, -39.0, 120.0)),
    (F::TireTemp2, "VCSEC_TPMSTemperature2", Number(Q::Temperature, -39.0, 120.0)),
    (F::TireTemp3, "VCSEC_TPMSTemperature3", Number(Q::Temperature, -39.0, 120.0)),
    // the sensors' own batteries (3 V lithium cells), on the same pages: raw 0 (1.5 V) and 255 are no reading
    (F::TireVolt0, "VCSEC_TPMSBatVoltage0", Number(Q::Voltage, 1.6, 3.9)),
    (F::TireVolt1, "VCSEC_TPMSBatVoltage1", Number(Q::Voltage, 1.6, 3.9)),
    (F::TireVolt2, "VCSEC_TPMSBatVoltage2", Number(Q::Voltage, 1.6, 3.9)),
    (F::TireVolt3, "VCSEC_TPMSBatVoltage3", Number(Q::Voltage, 1.6, 3.9)),
    (F::DistanceMiles, "UI_distanceUnits", Flag),
    (F::KeepClimate, "UI_hvacReqKeepClimateOn", Named(Names::KeepClimate)),
    // the left body controller (0x102) has the left doors, the right one (0x103) the right doors and the trunk
    (F::DoorFl, "VCLEFT_frontLatchStatus", Named(Names::Latch)),
    (F::DoorRl, "VCLEFT_rearLatchStatus", Named(Names::Latch)),
    (F::DoorFr, "VCRIGHT_frontLatchStatus", Named(Names::Latch)),
    (F::DoorRr, "VCRIGHT_rearLatchStatus", Named(Names::Latch)),
    // the trunk latch, else the power liftgate's state (0x142 page 0)
    (F::Trunk, "VCRIGHT_trunkLatchStatus", Named(Names::Latch)),
    (F::Trunk, "VCLEFT_liftgateState", Named(Names::Liftgate)),
    (F::Frunk, "VCFRONT_frunkLatchStatus", Named(Names::Latch)),
    (F::UserPresent, "UI_userPresent", Flag),
    // 0x243 page 0 (override.dbc's layout; the value names are the base file's)
    (F::Hvac, "VCRIGHT_hvacPowerState", Named(Names::Hvac)),
    (F::PrecondBattery, "UI_batteryPreconditioningRequest", Flag),
    (F::BatteryHeating, "UI_requestActiveBatteryHeating", Flag),
    // 0x33A, %: 7 bits reach 127
    (F::UsableSoc, "UI_uSOE", Number(Q::Percent, 0.0, 100.0)),
    (F::Cable, "CP_chargeCableState", Named(Names::Cable)),
    (F::ChargeDoor, "CP_chargeDoorOpen", Flag),
    (F::ChargeStatus, "BMS_uiChargeStatus", Named(Names::ChargeStatus)),
    (F::ChargeLimit, "UI_chargeTerminationPct", Number(Q::Percent, 0.0, 100.0)),
    (F::ChargeRequest, "UI_acChargeCurrentLimit", Number(Q::Current, 0.0, 127.0)),
    (F::PhaseA, "PCS_chgPHAEnable", Flag),
    (F::PhaseB, "PCS_chgPHBEnable", Flag),
    (F::PhaseC, "PCS_chgPHCEnable", Flag),
    // how the line is connected: 1 one phase, 2 three phases, 3 three phases in delta; 0 is not available. (The legs
    // above are the charger's own: on one phase it may run two or three of them side by side)
    (F::GridConfig, "PCS_gridConfig", Number(Q::Plain, 1.0, 3.0)),
    // the AC current limits: the EVSE's pilot and the cable's (0x21D), the car's own (0x13D; 0x23D has a signal of
    // the same name)
    (F::PilotLimit, "CP_pilotCurrent", Number(Q::Current, 0.0, 127.5)),
    (F::CableLimit, "CP_cableCurrentLimit", Number(Q::Current, 0.0, 127.5)),
    (F::CarLimit, "CP_acChargeCurrentLimit_13D", Number(Q::Current, 0.0, 127.5)),
    // 0x132: in minutes (the DBC's unit, despite the name); 4095 (all bits set) is not available
    (F::TimeToFull, "ChargeHoursRemaining132", Number(Q::Minutes, 0.0, 4094.0)),
    // the car's own soft tyre warning (0x123): override.dbc empties 0x123 (paged on recent firmware), so the Model
    // 3/Y set doesn't have it, and the recommended pressures (0x219 page 4, override.dbc) are used instead. Raw 0 is
    // no reading: a car that has no recommended pressure to give sends page 4 with both at 0, never anything else,
    // and no tyre is recommended under [`MIN_RECOMMENDED_BAR`] (255 is SNA)
    (F::TpmsWarning, "UI_a014_TPMSSoftWarning", Flag),
    (F::TireRecFront, "VCSEC_TPMSRecommendedPressure0", Number(Q::Pressure, MIN_RECOMMENDED_BAR, 6.36)),
    (F::TireRecRear, "VCSEC_TPMSRecommendedPressure1", Number(Q::Pressure, MIN_RECOMMENDED_BAR, 6.36)),
    // which wheel each 0x219 tyre sensor is on (pages 0-3): 0 FL, 1 FR, 2 RL, 3 RR; 4 is the car not knowing yet
    // (`wheel_of_sensors` reads it)
    (F::TireLoc0, "VCSEC_TPMSLocation0", Number(Q::Plain, 0.0, 4.0)),
    (F::TireLoc1, "VCSEC_TPMSLocation1", Number(Q::Plain, 0.0, 4.0)),
    (F::TireLoc2, "VCSEC_TPMSLocation2", Number(Q::Plain, 0.0, 4.0)),
    (F::TireLoc3, "VCSEC_TPMSLocation3", Number(Q::Plain, 0.0, 4.0)),
    // 0x082, kWh (signed); SNA and TRIP_TOO_LONG are not available
    (F::EnergyAtDest, "UI_energyAtDestination", Number(Q::Energy, -327.67, 327.67)),
    // 0x238 on the chassis bus (the legacy set has it too, 0x3C8)
    (F::Navigating, "UI_navRouteActive", Flag),
    // 0x343 (model3y-opendbc.dbc)
    (F::Ota, "VCRIGHT_OTAState", Flag),
    // 0x212 (BMS_status): the controller's state and its high voltage state, as the DBC's codes (the battery health
    // test may show as BMS_TEST 8 or BMS_DIAG 10: not confirmed), and the pack's request to keep it warm
    (F::BmsState, "BMS_state", Number(Q::Plain, 0.0, 15.0)),
    (F::BmsHvState, "BMS_hvState", Number(Q::Plain, 0.0, 7.0)),
    (F::KeepWarm, "BMS_keepWarmRequest", Flag),
    // 0x287: the PTC heaters' currents (A) and voltage (V), whose product is the heating power
    (F::PtcLeft, "PTC_leftCurrentHV", Number(Q::Current, 0.0, 100.0)),
    (F::PtcRight, "PTC_rightCurrentHV", Number(Q::Current, 0.0, 100.0)),
    (F::PtcVolts, "PTC_voltageHV", Number(Q::Voltage, 0.0, 600.0)),
    // 0x2E1 (multiplexed) and 0x241: the battery is being heated, and the waste heat asked for
    (F::HeatingActive, "VCFRONT_isActiveHeatingBattery", Flag),
    (F::WasteHeat, "VCFRONT_wasteHeatRequestType", Number(Q::Plain, 0.0, 2.0)),
];

/// The position signals that go together, best first: (latitude, longitude, accuracy) of one message.
pub(crate) const GPS_GROUPS: &[[&str; 3]] =
    &[["GPSLatitude04F", "GPSLongitude04F", "GPSAccuracy04F"], ["MCU_latitude", "MCU_longitude", "MCU_gpsAccuracy"]];

/// Codes kept for gears and charger types (a slot holds an f64).
pub(crate) fn gear_code(g: Gear) -> f64 {
    match g {
        Gear::P => 1.0,
        Gear::R => 2.0,
        Gear::N => 3.0,
        Gear::D => 4.0,
    }
}

pub(crate) fn gear_of(code: f64) -> Option<Gear> {
    match code as i64 {
        1 => Some(Gear::P),
        2 => Some(Gear::R),
        3 => Some(Gear::N),
        4 => Some(Gear::D),
        _ => None,
    }
}

/// 0: no charger plugged in; 1: AC; 2: DC.
pub(crate) fn charger_of(code: f64) -> Option<ChargeKind> {
    match code as i64 {
        1 => Some(ChargeKind::Ac),
        2 => Some(ChargeKind::Dc),
        _ => None,
    }
}

/// One wanted signal, resolved in a DBC set.
#[derive(Debug, Clone)]
pub(crate) struct Cand {
    pub kind: Kind,
    pub conv: Conv,
    /// The DBC's own bounds, when it gives some.
    pub bounds: Option<(f64, f64)>,
    /// Values the DBC names "not available" (SNA, INVALID, UNKNOWN ...).
    pub not_available: Vec<f64>,
    /// Value → code, for gears, charger types and named states.
    pub codes: Vec<(f64, f64)>,
    /// Value → its name in lower case, for car configuration words.
    pub labels: Vec<(f64, String)>,
}

fn same(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(1.0)
}

impl Cand {
    /// A decoded value as this field keeps it, or `None` when it says "not available" (which clears what was held).
    pub fn read(&self, v: f64) -> Option<f64> {
        if !v.is_finite() || self.not_available.iter().any(|&n| same(n, v)) {
            return None;
        }
        if let Some((lo, hi)) = self.bounds {
            let slack = 1e-9 * hi.abs().max(lo.abs()).max(1.0);
            if v < lo - slack || v > hi + slack {
                return None;
            }
        }
        match self.kind {
            Number(_, lo, hi) => Some(self.conv.apply(v)).filter(|x| (lo..=hi).contains(x)),
            ChargingWhen(_) => Some(v),
            Flag => (v == 0.0 || v == 1.0).then_some(v),
            Config => (v >= 0.0 && v.fract() == 0.0).then_some(v),
            Kind::Gear | ChargerType | Named(_) => self.codes.iter().find(|(k, _)| same(*k, v)).map(|(_, c)| *c),
        }
    }

    /// [`Self::read`] without the DBC's own bounds (a value read with another layout than the DBC's).
    pub fn read_unbounded(&self, v: f64) -> Option<f64> {
        let mut c = self.clone();
        c.bounds = None;
        c.read(v)
    }

    /// A configuration word's text: its value name, or `code_<n>` for a value the DBC has no name for.
    pub fn label(&self, v: f64) -> String {
        match self.labels.iter().find(|(k, _)| same(*k, v)) {
            Some((_, l)) => l.clone(),
            None => format!("code_{}", v as i64),
        }
    }
}

/// The wanted signals of one DBC set.
#[derive(Debug, Default)]
pub(crate) struct Table {
    /// The candidates of each series (one series can feed two fields: the charge status).
    pub by_series: HashMap<&'static str, Vec<usize>>,
    /// The same by message: of each message with a wanted signal, those signals (their place in the message, in its
    /// order) with their candidates and whether they are the Screenmate's own position ([`dbc::INTERNAL_SERIES`]).
    pub by_message: HashMap<u32, Vec<Wanted>>,
    pub cands: Vec<Cand>,
    /// Candidates by field, best first.
    pub fields: Vec<Vec<usize>>,
    /// Position groups present in the set: (latitude, longitude, accuracy) candidates.
    pub gps: Vec<[usize; 3]>,
    /// Wanted series the set doesn't have or whose unit isn't known (for tests and notes).
    pub missing: Vec<&'static str>,
    /// Where the pack's bricks are in the set (0x401, 0x332); `None` for a set without 0x401 (the legacy S/X one).
    pub bricks: Option<BrickSignals>,
}

/// The message with every brick's voltage.
pub(crate) const BRICK_VOLTAGES_MESSAGE: u32 = 0x401;
/// The message with the coolest and warmest temperature sensor of the pack (and the bricks with the highest and
/// lowest voltage).
pub(crate) const BRICK_EXTREMES_MESSAGE: u32 = 0x332;

/// Where the pack's bricks are in a DBC set ([`Table::bricks`]).
#[derive(Debug)]
pub(crate) struct BrickSignals {
    /// The signal (its place in message 0x401) of brick `n + 1`'s voltage (page `n / 3`, bit `16 + 16 * (n % 3)`): `None` where the
    /// message has none.
    pub by_brick: Vec<Option<usize>>,
    /// In message 0x332: the signals of the coolest temperature, the warmest one, the coolest sensor's number and
    /// the warmest one's.
    pub temp_signal: [Option<usize>; 4],
    /// The candidates (in [`Table::cands`]) that read the coolest and the warmest temperature (the unit's conversion
    /// and the not available values of the sample's own brick temperatures).
    pub temp_cand: [Option<usize>; 2],
}

/// The pack's brick signals in a set.
fn brick_signals(profile: dbc::Profile, t: &Table) -> Option<BrickSignals> {
    let dbc = profile.dbc();
    let volts = dbc.messages.get(&BRICK_VOLTAGES_MESSAGE)?;
    let mut by_brick: Vec<Option<usize>> = Vec::new();
    for (i, s) in volts.signals.iter().enumerate() {
        if !s.series.starts_with("Brick") {
            continue;
        }
        // by place, not by the name's number: page m has the bricks 3m + 1 to 3m + 3 at bits 16, 32 and 48 (the
        // DBC's page 11 names its first two the other way round: `Brick34` at 16 and `Brick33` at 32)
        let dbc::Mux::Value(page) = s.mux else { continue };
        let slot = match (s.start, s.length) {
            (16, 16) => 0,
            (32, 16) => 1,
            (48, 16) => 2,
            _ => continue,
        };
        let n = 3 * page as usize + slot;
        if n >= MAX_BRICKS {
            continue;
        }
        if by_brick.len() <= n {
            by_brick.resize(n + 1, None);
        }
        by_brick[n] = Some(i);
    }
    let extremes = dbc.messages.get(&BRICK_EXTREMES_MESSAGE);
    let find = |series: &str| extremes.and_then(|m| m.signals.iter().position(|s| s.series == series));
    let temp_signal = [
        find("BattBrickTempMin332"),
        find("BattBrickTempMax332"),
        find("BattBrickTempMinNum332"),
        find("BattBrickempMaxNum332"),
    ];
    let cand = |series: &str| t.by_series.get(series).and_then(|c| c.first().copied());
    let temp_cand = [cand("BattBrickTempMin332"), cand("BattBrickTempMax332")];
    Some(BrickSignals { by_brick, temp_signal, temp_cand })
}

/// The most bricks a pack has to be told of: 0x401's 37 pages of 3.
pub(crate) const MAX_BRICKS: usize = 111;

/// One wanted signal of a message ([`Table::by_message`]).
#[derive(Debug)]
pub(crate) struct Wanted {
    pub signal: usize,
    pub cands: Vec<usize>,
    pub internal: bool,
}

fn not_available(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    // (a tyre sensor whose wheel the car has not learned is a word of its own: `wheel_of_sensors` reads it)
    if n == "LOCATION_UNKNOWN" {
        return false;
    }
    n == "SNA" || n.ends_with("_SNA") || n.contains("NOT_AVAILABLE") || n.contains("NOTAVAILABLE") || {
        // TRIP_TOO_LONG: the energy at the destination isn't worked out
        n.contains("INVALID") || n.contains("UNKNOWN") || n == "TRIP_TOO_LONG"
    }
}

/// The code a value name gives by a [`Names`] rule, `None` for "not available".
fn named_code(rule: Names, name: &str) -> Option<f64> {
    let n = name.to_ascii_uppercase();
    let code = match rule {
        Names::Latch => match n.strip_prefix("LATCH_").unwrap_or(&n) {
            "CLOSED" => 0,
            "OPENED" | "OPENING" | "AJAR" | "CLOSING" => 1,
            _ => return None,
        },
        Names::Liftgate => match n.strip_prefix("PLG_STATE_").unwrap_or(&n) {
            "CLOSED" => 0,
            "OPENING" | "CLOSING" | "BACKOFF" | "LATCH_OPENING" | "LATCH_CLOSING" | "LATCH_EXIT" | "LATCH_ENTRY"
            | "END_OF_TRAVEL" => 1,
            _ => return None,
        },
        Names::Hvac => match n.as_str() {
            "OFF" => 0,
            "ON" => 1,
            "PRECONDITION" => 2,
            o if o.starts_with("OVERHEAT_PROTECT") => 3,
            _ => return None,
        },
        Names::KeepClimate => match n.rsplit('_').next().unwrap_or("") {
            "OFF" => 0,
            "ON" => 1,
            "DOG" => 2,
            "PARTY" | "CAMP" => 3,
            _ => return None,
        },
        Names::ChargeStatus => match n.strip_prefix("BMS_").unwrap_or(&n) {
            "DISCONNECTED" => 0,
            "NO_POWER" => 1,
            "ABOUT_TO_CHARGE" => 2,
            "CHARGING" => 3,
            "CHARGE_COMPLETE" | "COMPLETE" => 4,
            "CHARGE_STOPPED" | "STOPPED" => 5,
            _ => return None,
        },
        Names::Cable if not_available(&n) => return None,
        Names::Cable if n.ends_with("NOT_CONNECTED") => 0,
        Names::Cable if n.ends_with("CONNECTED") => 1,
        Names::Cable => return None,
        Names::Side => match n.as_str() {
            "LEFT" => 0,
            "RIGHT" => 1,
            _ => return None,
        },
        Names::Epb => match n.as_str() {
            "PARKENGAGED" => 1,
            "DRIVERELEASED" => 0,
            _ => return None,
        },
        Names::PowerState => match n.strip_prefix("VEHICLE_POWER_STATE_").unwrap_or(&n) {
            "OFF" => 0,
            "CONDITIONING" => 1,
            "ACCESSORY" => 2,
            "DRIVE" => 3,
            _ => return None,
        },
        Names::Lamp => match n.as_str() {
            "LIGHT_OFF" => 0,
            "LIGHT_ON" => 1,
            _ => return None,
        },
        Names::Blinker => match n.as_str() {
            "TURN_SIGNAL_OFF" => 0,
            "TURN_SIGNAL_ACTIVE_LOW" | "TURN_SIGNAL_ACTIVE_HIGH" => 1,
            _ => return None,
        },
        Names::Trailer => match n.strip_prefix("TRAILER_LIGHT_DETECTION_").unwrap_or(&n) {
            "NOT_DETECTED" => 0,
            "DETECTED" => 1,
            "FAULT" => 2,
            _ => return None,
        },
    };
    Some(f64::from(code))
}

fn gear_named(name: &str) -> Option<Gear> {
    let n = name.to_ascii_uppercase();
    match n.rsplit('_').next().unwrap_or("") {
        "P" | "PARK" => Some(Gear::P),
        "R" | "REVERSE" => Some(Gear::R),
        "N" | "NEUTRAL" => Some(Gear::N),
        "D" | "DRIVE" => Some(Gear::D),
        _ => None,
    }
}

fn charger_named(name: &str) -> f64 {
    let n = name.to_ascii_uppercase();
    let words: Vec<&str> = n.split('_').collect();
    if words.contains(&"DC") {
        2.0
    } else if words.contains(&"AC") {
        1.0
    } else {
        0.0
    }
}

/// No car's odometer reads more (km).
pub(crate) const MAX_ODOMETER_KM: f64 = 2.0e6;

/// The lowest recommended tyre pressure that is one (bar): [`model::MIN_RECOMMENDED_BAR`], kept in the model so
/// that MQTT judges by the same figure.
pub use model::MIN_RECOMMENDED_BAR;

/// The coldest a charge port pin reads (°C): just above the raw 0 of `CP_pinTemperature1` to `3` (-55 °C, which the
/// car sends for no reading). Raw 1 is -54.196 °C. A stored Now's pin of -55 °C from before this rule is dropped when
/// the Now is read; the stored history keeps no pins, so no rebuild is needed.
pub const CHARGE_PIN_MIN_C: f64 = -54.5;

/// The coldest coolant at an inlet that is a reading (°C): just above the raw 0 of `VCFRONT_tempCoolantBatInlet` and
/// `VCFRONT_tempCoolantPTInlet` (-40 °C, an empty frame's). Raw 1 is -39.875 °C. A stored Now's -40 °C from before this
/// rule is dropped when the Now is read; the stored history keeps neither, so no rebuild is needed.
pub const COOLANT_MIN_C: f64 = -39.95;

/// The value of a raw one a signal's value names give: a signed signal's may give its raw bits unsigned
/// (UI_energyAtDestination's SNA is 32768).
fn scaled(sig: &dbc::Signal, raw: i64) -> f64 {
    let half = (sig.signed && (1..=64).contains(&sig.length)).then(|| 1i128 << (sig.length - 1));
    let raw = match half {
        Some(h) if i128::from(raw) >= h && i128::from(raw) < 2 * h => i128::from(raw) - 2 * h,
        _ => i128::from(raw),
    };
    raw as f64 * sig.factor + sig.offset
}

/// The value of an unsigned signal with every bit set.
fn all_bits(sig: &dbc::Signal) -> Option<f64> {
    (!sig.signed && (1..=63).contains(&sig.length) && sig.factor != 0.0)
        .then(|| ((1u64 << sig.length) - 1) as f64 * sig.factor + sig.offset)
}

/// The values a signal's DBC names "not available".
fn named_unavailable(sig: &dbc::Signal) -> Vec<f64> {
    let names = || sig.values.iter().flatten().filter(|(_, n)| not_available(n));
    let mut out: Vec<f64> = names().map(|(&r, _)| scaled(sig, r)).collect();
    // a value name given in the signal's units, not its raw bits (Odometer3B6's SNA is 4294967, its 32 bits all set
    // times 0.001): the raw value with every bit set is the one not available
    if let Some(v) = all_bits(sig) {
        let all = ((1u64 << sig.length) - 1) as f64;
        if names().any(|(&r, _)| r as f64 == v.trunc() && r as f64 != all) {
            out.push(v);
        }
    }
    out
}

/// The values a signal is sent with when the car has no reading of it: those its DBC names so (`SNA`, ...), and an
/// empty (raw 0) or full (every bit set) field where Sentry Mate's own table (`WANTED`) reads that as no reading and
/// the DBC gives it no other name. Of a temperature, also what none can be: one below absolute zero, and one of
/// [`COLDEST_C`] or colder that is below the DBC's own range or an empty field's. Any other value stands, however odd
/// (-40 °C at raw 0 may be a real one). Used only as a log is read for an answer, never for what is stored: a change
/// here makes no history again.
#[derive(Debug, Clone, Default)]
pub struct NoReading {
    values: Vec<f64>,
    /// A temperature's lowest value: the DBC's, or absolute zero (°C).
    lowest_c: Option<f64>,
}

/// Absolute zero (°C).
const ABSOLUTE_ZERO_C: f64 = -273.15;

/// A temperature this cold (°C) is a reading only where the DBC's range holds it and its field is not empty.
const COLDEST_C: f64 = -50.0;

impl NoReading {
    pub fn of(profile: dbc::Profile, sig: &dbc::Signal) -> NoReading {
        let mut out = named_unavailable(sig);
        let t = table(profile);
        if let Some(cands) = t.by_series.get(sig.series.as_str()) {
            // (a name that is not "not available" says what the value is: a speed limit's NONE is no limit)
            let named = |v: f64| sig.values.iter().flatten().any(|(&raw, _)| same(scaled(sig, raw), v));
            let unread = |v: f64| !named(v) && cands.iter().all(|&c| t.cands[c].read(v).is_none());
            out.extend([Some(sig.offset), all_bits(sig)].into_iter().flatten().filter(|&v| unread(v)));
        }
        let lowest = if sig.min < sig.max { sig.min.max(ABSOLUTE_ZERO_C) } else { ABSOLUTE_ZERO_C };
        let lowest_c = (sig.unit == "C").then_some(lowest);
        if lowest_c.is_some() && !sig.signed && sig.offset <= COLDEST_C {
            out.push(sig.offset);
        }
        NoReading { values: out, lowest_c }
    }

    /// Whether a decoded value of the signal is no reading.
    pub fn is(&self, v: f64) -> bool {
        self.values.iter().any(|&n| same(n, v)) || self.lowest_c.is_some_and(|low| v <= COLDEST_C && v < low)
    }
}

fn resolve(kind: Kind, sig: &dbc::Signal) -> Option<Cand> {
    let conv = match kind {
        Number(q, _, _) => conversion(q, &sig.unit)?,
        _ => Conv::SAME,
    };
    let scaled = |raw: i64| scaled(sig, raw);
    let names = sig.values.iter().flatten();
    let mut unavailable = named_unavailable(sig);
    let mut labels = Vec::new();
    let codes = match kind {
        Kind::Gear => names.filter_map(|(&r, n)| gear_named(n).map(|g| (scaled(r), gear_code(g)))).collect(),
        ChargerType => names.filter(|(_, n)| !not_available(n)).map(|(&r, n)| (scaled(r), charger_named(n))).collect(),
        Named(rule) => {
            let mut codes = Vec::new();
            for (&r, n) in names {
                match named_code(rule, n) {
                    Some(c) => codes.push((scaled(r), c)),
                    None => unavailable.push(scaled(r)),
                }
            }
            codes
        }
        Config => {
            labels = names.filter(|(_, n)| !not_available(n)).map(|(&r, n)| (scaled(r), n.to_lowercase())).collect();
            Vec::new()
        }
        _ => Vec::new(),
    };
    if matches!(kind, Kind::Gear | ChargerType | Named(_) | Config) && sig.values.is_none() {
        return None;
    }
    let bounds = (sig.min < sig.max).then_some((sig.min, sig.max));
    Some(Cand { kind, conv, bounds, not_available: unavailable, codes, labels })
}

fn build(profile: dbc::Profile) -> Table {
    let mut series: HashMap<&str, &dbc::Signal> = HashMap::new();
    for m in profile.dbc().messages.values() {
        for s in &m.signals {
            series.insert(s.series.as_str(), s);
        }
    }
    let mut t = Table { fields: vec![Vec::new(); FIELDS], ..Table::default() };
    for &(field, name, kind) in WANTED {
        match series.get(name).and_then(|sig| resolve(kind, sig)) {
            Some(c) => {
                t.by_series.entry(name).or_default().push(t.cands.len());
                t.fields[field as usize].push(t.cands.len());
                t.cands.push(c);
            }
            None => t.missing.push(name),
        }
    }
    for group in GPS_GROUPS {
        if let [Some(a), Some(b), Some(c)] = group.map(|n| t.by_series.get(n).and_then(|v| v.first().copied())) {
            t.gps.push([a, b, c]);
        }
    }
    for m in profile.dbc().messages.values() {
        let wanted: Vec<Wanted> = m
            .signals
            .iter()
            .enumerate()
            .filter_map(|(signal, s)| {
                let cands = t.by_series.get(s.series.as_str())?.clone();
                Some(Wanted { signal, cands, internal: dbc::INTERNAL_SERIES.contains(&s.series.as_str()) })
            })
            .collect();
        if !wanted.is_empty() {
            t.by_message.insert(m.id, wanted);
        }
    }
    t.bricks = brick_signals(profile, &t);
    t
}

impl Table {
    /// The first candidate of a series (for tests).
    #[cfg(test)]
    pub fn cand(&self, series: &str) -> &Cand {
        &self.cands[self.by_series[series][0]]
    }
}

/// The wanted signals ([`Table::by_message`]) of each message by its 11-bit id, made once per DBC set: every frame a
/// sample may be made of is looked up here first. (An id over 11 bits is looked up in the table itself.)
pub(crate) fn wanted_by_low_id(profile: dbc::Profile) -> &'static [Option<&'static [Wanted]>] {
    static TESLA_3Y: OnceLock<Vec<Option<&'static [Wanted]>>> = OnceLock::new();
    static SX_LEGACY: OnceLock<Vec<Option<&'static [Wanted]>>> = OnceLock::new();
    let made = match profile {
        dbc::Profile::Tesla3Y => &TESLA_3Y,
        dbc::Profile::TeslaSxLegacy => &SX_LEGACY,
    };
    made.get_or_init(|| (0..0x800).map(|id| table(profile).by_message.get(&id).map(Vec::as_slice)).collect())
}

/// The table of a DBC set, made once.
pub(crate) fn table(profile: dbc::Profile) -> &'static Table {
    static TESLA_3Y: OnceLock<Table> = OnceLock::new();
    static SX_LEGACY: OnceLock<Table> = OnceLock::new();
    match profile {
        dbc::Profile::Tesla3Y => TESLA_3Y.get_or_init(|| build(profile)),
        dbc::Profile::TeslaSxLegacy => SX_LEGACY.get_or_init(|| build(profile)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_wanted_signals_by_low_id_are_the_tables() {
        for profile in [dbc::Profile::Tesla3Y, dbc::Profile::TeslaSxLegacy] {
            let (t, low) = (table(profile), wanted_by_low_id(profile));
            assert_eq!(low.len(), 0x800);
            for (id, ws) in low.iter().enumerate() {
                let want = t.by_message.get(&(id as u32));
                assert_eq!(ws.map(<[Wanted]>::as_ptr), want.map(|w| w.as_ptr()), "{} {id:03X}", profile.name());
                assert_eq!(ws.map(<[Wanted]>::len), want.map(Vec::len));
            }
            assert!(low.iter().flatten().count() > 10);
        }
    }

    #[test]
    fn every_model_3_y_signal_is_in_its_set_with_a_known_unit() {
        let t = table(dbc::Profile::Tesla3Y);
        // only the legacy set's signals are missing from the Model 3/Y set
        let legacy_only = [
            "DI_vehicleSpeed_116",
            "DI_vehicleSpeed_118",
            "DI_gear_116",
            "DI_gear_118",
            "Odometer5D8",
            "SOCUI302",
            "RatedRange338",
            "IdealRange338",
            "BattVoltage102",
            "BattTemp102",
            "ChargerPower222",
            "ChargerVoltage28C",
            "MCU_latitude",
            "MCU_longitude",
            "MCU_gpsAccuracy",
            "MCU_elevation",
            "MotorTemp306",
            // emptied by override.dbc (0x123 is paged on recent firmware): tire_low uses the recommended pressures
            "UI_a014_TPMSSoftWarning",
        ];
        let unexpected: Vec<_> = t.missing.iter().filter(|m| !legacy_only.contains(m)).collect();
        assert!(unexpected.is_empty(), "not resolved in the Model 3/Y set: {unexpected:?}");
        assert_eq!(t.gps.len(), 1);
        // units from the DBC: UI_Range is miles, the odometers km
        let range = t.cand("UI_Range");
        assert!((range.read(256.0).unwrap() - 411.992_064).abs() < 1e-6);
        assert_eq!(t.cand("Odometer3B6").read(1234.5), Some(1234.5));
        // its 32 bits all set: not available (the DBC names 4294967, in km), and nothing past 2,000,000 km
        assert_eq!(t.cand("Odometer3B6").read(4_294_967.295), None);
        assert_eq!(t.cand("Odometer3B6").read(2_500_000.0), None);
        assert_eq!(t.cand("UI_odometer").read(1_677_721.5), None, "UI_odometer's SNA");
        // value names: gears, "not available", charger types
        let gear = t.cand("DI_gear");
        assert_eq!(gear.read(1.0).and_then(gear_of), Some(Gear::P));
        assert_eq!(gear.read(4.0).and_then(gear_of), Some(Gear::D));
        assert_eq!(gear.read(7.0), None, "DI_GEAR_SNA");
        assert_eq!(gear.read(0.0), None, "DI_GEAR_INVALID");
        let kind = t.cand("CP_evseChargeType");
        assert_eq!(kind.read(1.0).and_then(charger_of), Some(ChargeKind::Dc));
        assert_eq!(kind.read(2.0).and_then(charger_of), Some(ChargeKind::Ac));
        assert_eq!(kind.read(0.0), Some(0.0), "no charger: known, and none");
        // past the DBC's range or the field's: not available
        let acc = t.cand("GPSAccuracy04F");
        assert_eq!(acc.read(25.4), None);
        assert_eq!(acc.read(25.0), Some(25.0));
        assert_eq!(t.cand("SOCUI292").read(102.0), None);
        assert_eq!(t.cand("SOCUI292").read(4.7), Some(4.7));
        assert!(!t.by_series.contains_key("UI_SOC"), "0x33A reads a constant 71 on a 2022 Model Y: not used");
        assert!(!t.by_series.contains_key("UI_idealRange"), "0x33A's ideal range is a counter, not a range");
        assert!(t.fields[Field::IdealRange as usize].is_empty(), "no ideal range from a Model 3/Y's CAN");
        assert_eq!(t.cand("VCSEC_TPMSPressure0").read(6.375), None);
        // the recommended pressures: raw 0 is no reading, raw 255 SNA
        for name in ["VCSEC_TPMSRecommendedPressure0", "VCSEC_TPMSRecommendedPressure1"] {
            let rec = t.cand(name);
            assert_eq!((rec.read(0.0), rec.read(6.375), rec.read(2.9)), (None, None, Some(2.9)), "{name}");
        }
        // the sensor's wheel: LOCATION_RR is 3, LOCATION_UNKNOWN (4) is kept
        assert_eq!(t.cand("VCSEC_TPMSLocation2").read(3.0), Some(3.0));
        assert_eq!(t.cand("VCSEC_TPMSLocation2").read(4.0), Some(4.0), "the car does not know yet");
        assert_eq!(t.cand("VCSEC_TPMSLocation2").read(5.0), None);
        // the less frequent values: value names by their rules
        let latch = t.cand("VCLEFT_frontLatchStatus");
        assert_eq!(
            (latch.read(2.0), latch.read(5.0), latch.read(0.0), latch.read(8.0)),
            (Some(0.0), Some(1.0), None, None)
        );
        let gate = t.cand("VCLEFT_liftgateState");
        assert_eq!(
            (gate.read(5.0), gate.read(11.0), gate.read(8.0), gate.read(1.0)),
            (Some(0.0), Some(1.0), None, None)
        );
        let hvac = t.cand("VCRIGHT_hvacPowerState");
        assert_eq!((hvac.read(2.0), hvac.read(3.0), hvac.read(4.0)), (Some(2.0), Some(3.0), Some(3.0)));
        assert_eq!(t.cand("CP_chargeCableState").read(1.0), Some(0.0), "NOT_CONNECTED");
        assert_eq!(t.cand("CP_chargeCableState").read(0.0), None, "UNKNOWN_SNA");
        assert_eq!(t.cand("UI_hvacReqKeepClimateOn").read(3.0), Some(3.0), "PARTY");
        // the power state, the right body controller's first
        for name in ["VCRIGHT_vehiclePowerStateDBG", "VCLEFT_vehiclePowerStateDBG"] {
            let p = t.cand(name);
            assert_eq!(
                (p.read(0.0), p.read(1.0), p.read(2.0), p.read(3.0)),
                (Some(0.0), Some(1.0), Some(2.0), Some(3.0))
            );
        }
        assert_eq!(t.fields[Field::PowerState as usize].len(), 2, "0x225, else 0x242");
        // the parking brake: engaged 1, released 0, on the move not available
        for name in ["EPBLunitStatus288", "EPBRunitStatus228"] {
            let epb = t.cand(name);
            assert_eq!(
                (epb.read(3.0), epb.read(1.0), epb.read(8.0), epb.read(10.0)),
                (Some(1.0), Some(0.0), None, None)
            );
        }
        assert_eq!(t.fields[Field::Display as usize].len(), 2, "0x00C, else 0x353");
        assert_eq!(t.cand("UI_accessoryPowerRequest").read(1.0), Some(1.0));
        // tow mode, and a trailer's wiring: NOT_DETECTED 0, DETECTED 1, FAULT 2, SNA not available
        let tow = t.cand("UI_trailerMode");
        assert_eq!((tow.read(0.0), tow.read(1.0)), (Some(0.0), Some(1.0)));
        let trailer = t.cand("VCLEFT_trailerDetected");
        assert_eq!(
            (trailer.read(3.0), trailer.read(2.0), trailer.read(1.0), trailer.read(0.0)),
            (Some(0.0), Some(1.0), Some(2.0), None)
        );
        // the battery's coolant inlet: 0.125 °C a bit from -40 °C; raw 1023 (87.875 °C) is SNA
        let inlet = t.cand("VCFRONT_tempCoolantBatInlet");
        assert_eq!(inlet.read(24.5), Some(24.5));
        assert_eq!((inlet.read(-40.0), inlet.read(-39.875)), (None, Some(-39.875)), "raw 0 is an empty frame's");
        assert_eq!(t.cand("VCFRONT_tempCoolantPTInlet").read(-40.0), None);
        assert_eq!(inlet.read(87.875), None, "SNA");
        assert_eq!(t.cand("VCFRONT_tempCoolantPTInlet").read(215.875), None, "SNA");
        assert_eq!(t.cand("DAS_setSpeed").read(409.5), None, "SNA");
        assert_eq!(t.cand("DAS_setSpeed").read(104.6), Some(104.6));
        let limit = t.cand("DAS_fusedSpeedLimit");
        assert_eq!((limit.read(0.0), limit.read(155.0), limit.read(65.0)), (None, None, Some(65.0)), "SNA, NONE");
        assert_eq!(t.cand("DIR_statorEndWindingTemp").read(215.0), None, "255: no reading");
        let paint = t.cand("GTW_exteriorColor");
        assert_eq!((paint.label(6.0), paint.label(4.0)), ("pearl_white".to_string(), "code_4".to_string()));
        let dest = t.cand("UI_energyAtDestination");
        assert_eq!((dest.read(327.67), dest.read(-327.68), dest.read(12.5)), (None, None, Some(12.5)));
        assert_eq!(t.cand("ChargeHoursRemaining132").read(4095.0), None);
        assert_eq!(t.cand("UI_acChargeCurrentLimit").read(127.0), None, "SNA");
        // one series, two fields
        assert_eq!(t.by_series["BMS_uiChargeStatus"].len(), 2);
    }

    #[test]
    fn magnet_raw_0_is_no_reading() {
        let t = table(dbc::Profile::Tesla3Y);
        for name in ["DIR_magnetTempEst", "DIF_magnetTempEst"] {
            let c = t.cand(name);
            assert_eq!(c.read(-40.0), None, "{name}: raw 0 is -40 °C, the car's SNA");
            assert_eq!(c.read(-39.0), Some(-39.0), "{name}: raw 1");
            assert_eq!(c.read(51.0), Some(51.0), "{name}");
            assert_eq!(c.read(180.0), Some(180.0), "{name}: raw 220, the DBC's top");
            assert_eq!(c.read(181.0), None, "{name}: past the DBC's range");
        }
    }

    #[test]
    fn inverter_raw_255_is_no_reading() {
        let t = table(dbc::Profile::Tesla3Y);
        for name in ["DI_IGBTJunctTemp", "DIF_IGBTJunctTemp"] {
            let c = t.cand(name);
            assert_eq!(c.read(215.0), None, "{name}: raw 255, SNA");
            assert_eq!(c.read(200.0), Some(200.0), "{name}: raw 240");
            assert_eq!(c.read(201.0), None, "{name}: past the DBC's range");
            assert_eq!(c.read(44.0), Some(44.0), "{name}");
        }
    }

    #[test]
    fn charge_pin_raw_0_and_255_are_no_reading() {
        let t = table(dbc::Profile::Tesla3Y);
        for name in ["CP_pinTemperature1", "CP_pinTemperature2", "CP_pinTemperature3"] {
            let c = t.cand(name);
            // raw 0 is -55 °C, the DBC's floor: what the car sends for no reading (shown as -67 °F before)
            assert_eq!(c.read(-55.0), None, "{name}: raw 0, no reading");
            let raw_1 = c.read(0.803_922 - 55.0).unwrap();
            assert!((raw_1 + 54.196).abs() < 1e-3, "{name}: raw 1 is a reading: {raw_1}");
            assert!(raw_1 > CHARGE_PIN_MIN_C, "the floor lies between raw 0 and raw 1");
            // raw 255 is 255 * 0.803922 - 55 = 150.0001 °C
            assert_eq!(c.read(255.0 * 0.803_922 - 55.0), None, "{name}: raw 255, SNA");
            let raw_254 = c.read(254.0 * 0.803_922 - 55.0).unwrap();
            assert!((raw_254 - 149.196).abs() < 1e-3, "{name}: {raw_254}");
            let warm = c.read(24.0).unwrap();
            assert!((warm - 24.0).abs() < 1e-9, "{name}: {warm}");
        }
    }

    /// What the Signals list shows as not available: what the DBC or the table above says is no reading, and
    /// temperatures none can be.
    #[test]
    fn a_signal_has_no_reading_only_where_the_dbc_or_the_table_says_so_or_no_temperature_can_be_it() {
        let profile = dbc::Profile::Tesla3Y;
        let of = |series: &str| {
            let mut all = profile.dbc().messages.values().flat_map(|m| &m.signals);
            NoReading::of(profile, all.find(|s| s.series == series).unwrap_or_else(|| panic!("{series}")))
        };
        // named by the DBC: every bit set, a signed field's lowest, and one named in the signal's own unit
        let tyre = of("VCSEC_TPMSTemperature0");
        assert!(tyre.is(215.0) && !tyre.is(21.0));
        assert!(!tyre.is(150.0), "an odd value is the car's own: only an empty or full field is no reading");
        let dest = of("UI_energyAtDestination");
        assert!(dest.is(-327.68) && !dest.is(-3.2));
        let odo = of("Odometer3B6");
        assert!(odo.is(f64::from(u32::MAX) * 0.001) && !odo.is(43_210.5));
        // the table's: an empty field and a full one of the charge port's pins
        let pin = of("CP_pinTemperature1");
        assert!(pin.is(-55.0) && pin.is(255.0 * 0.803_922 - 55.0) && !pin.is(0.803_922 - 55.0) && !pin.is(18.0));
        // a 0 that is a reading stays one
        assert!(!of("v12vBattCurrent261").is(0.0) && !of("UI_hvacReqTempSetpointLeft").is(15.0));
        // the DBC's own name for a full field that is a state, not a missing reading
        let limit = of("DAS_fusedSpeedLimit");
        assert!(limit.is(0.0) && !limit.is(155.0) && !limit.is(50.0));
        // temperatures none can be: below absolute zero, an empty field's -50, far below the DBC's range
        for series in ["VCFRONT_IBSUnfilteredTemperature", "v12vBattTemp261"] {
            let t = of(series);
            assert!(t.is(-327.68) && t.is(-273.16) && !t.is(-273.0) && !t.is(-5.0) && !t.is(0.0), "{series}");
        }
        let board = of("CP_boardTemperature");
        assert!(board.is(-50.0) && !board.is(1.294_12 - 50.0) && !board.is(18.0));
        for series in ["VCFRONT_lccInletTempEstimate", "VCFRONT_chillerInletTempEstimate"] {
            let t = of(series);
            assert!(t.is(-64.0) && t.is(-50.0) && !t.is(-49.0) && !t.is(-40.0) && !t.is(0.0), "{series}");
        }
        // what may be a real one is left as sent: -40 at raw 0, one below the DBC's range that is not that cold, a
        // high one, an odd one
        let oil = of("FrontOilPumpFluidTemp396");
        assert!(!oil.is(-40.0) && !oil.is(-39.0) && !oil.is(-5.0));
        assert!(!of("VCRIGHT_thsTemperature").is(87.0));
        let high = of("VCFRONT_HCML_highBeamTemp");
        assert!(!high.is(194.0) && high.is(-61.0), "only the DBC's SNA");
        assert!(!of("VCFRONT_HCMR_lowBeamSpotTemp").is(-43.0));
        // a value of another unit may be this low
        assert!(!of("SmoothBattCurrent132").is(-300.0));
    }

    #[test]
    fn setpoint_above_hi_is_no_reading() {
        let t = table(dbc::Profile::Tesla3Y);
        for name in ["UI_hvacReqTempSetpointLeft", "UI_hvacReqTempSetpointRight"] {
            let c = t.cand(name);
            assert_eq!(c.read(15.0), Some(15.0), "{name}: raw 0 is LO, the lowest set point");
            assert_eq!(c.read(21.5), Some(21.5), "{name}");
            assert_eq!(c.read(28.0), Some(28.0), "{name}: raw 26 is HI, the highest");
            assert_eq!(c.read(28.5), None, "{name}: raw 27 is past HI");
            assert_eq!(c.read(30.5), None, "{name}: raw 31, all bits set");
        }
    }

    #[test]
    fn tyre_temperatures_read_from_raw_1_to_160_and_the_rest_are_no_reading() {
        let t = table(dbc::Profile::Tesla3Y);
        for i in 0..4 {
            let c = t.cand(&format!("VCSEC_TPMSTemperature{i}"));
            assert_eq!(c.read(215.0), None, "raw 255, SNA");
            assert_eq!(c.read(38.0), Some(38.0));
            assert_eq!(c.read(-40.0), None, "raw 0 is no reading");
            assert_eq!(c.read(-39.0), Some(-39.0), "raw 1");
            assert_eq!(c.read(120.0), Some(120.0), "raw 160, the hottest a tyre reads");
            assert_eq!(c.read(121.0), None, "raw 161 and up is no tyre temperature");
            assert_eq!(c.read(214.0), None, "raw 254");
        }
    }

    #[test]
    fn tyre_sensor_batteries_read_as_a_3_v_cell_and_the_rest_are_no_reading() {
        let t = table(dbc::Profile::Tesla3Y);
        for i in 0..4 {
            let c = t.cand(&format!("VCSEC_TPMSBatVoltage{i}"));
            assert_eq!(c.read(1.5), None, "raw 0");
            assert_eq!(c.read(2.98), Some(2.98));
            assert_eq!(c.read(2.4), Some(2.4), "a worn cell is a reading");
            assert_eq!(c.read(4.05), None, "raw 255, SNA");
        }
    }

    #[test]
    fn the_legacy_set_reads_its_own_signals() {
        let t = table(dbc::Profile::TeslaSxLegacy);
        for name in ["DI_vehicleSpeed_116", "DI_gear_118", "Odometer5D8", "SOCUI302", "RatedRange338", "BattVoltage102"]
        {
            assert!(t.by_series.contains_key(name), "{name}");
        }
        // miles in the file
        let odo = t.cand("Odometer5D8");
        assert!((odo.read(100.0).unwrap() - 160.9344).abs() < 1e-9);
        let power = t.cand("ChargerPower222");
        assert_eq!(power.read(7200.0), Some(7.2));
        assert_eq!(t.fields[Field::IdealRange as usize].len(), 1, "IdealRange338");
        assert_eq!(t.gps.len(), 1, "MCU_locationStatus");
    }

    #[test]
    fn names_that_mean_not_available() {
        for n in ["DI_GEAR_SNA", "SNA", "DI_GEAR_INVALID", "UNKNOWN_STATE", "VALUE_NOT_AVAILABLE"] {
            assert!(not_available(n), "{n}");
        }
        for n in ["DI_GEAR_P", "BMS_CHARGING", "SNAP"] {
            assert!(!not_available(n), "{n}");
        }
        assert_eq!(charger_named("NO_CHARGER_PRESENT"), 0.0);
        assert_eq!(charger_named("DC_CHARGER_PRESENT"), 2.0);
    }
}
