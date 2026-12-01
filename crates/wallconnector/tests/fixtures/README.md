Readings of real Gen 3 Wall Connectors, kept as they were sent (device readings only: no serial number, address or
other identity).

- `gen3_north_america_48a_vitals.json`: `/api/1/vitals` of a North American Gen 3 Wall Connector (part number
  `1457768-02-H`) on a single-phase 240 V supply while a car charged at 48 A. The car drew 48.5 A, so about 11.6 kW
  (the car showed 12.0 kW). The channels `currentA_a`, `currentB_a` and `currentC_a` read 22.3, 26.2 and 26.1 A and
  `voltageC_v` 120.5 V: they are not three phases, and adding them up gives 15.0 kW.
