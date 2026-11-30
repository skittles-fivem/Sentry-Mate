// The stats GET /api/v1/deck/now answers (docs/ui-api.md, "Stream Deck"), in the order the key picker lists them:
// [id, label]. One list for everything that names them: the server's table (crates/web/src/resources/stream_deck/
// stats.rs, whose tests read this file and the docs' list and require all three to agree), the key picker (pi.html)
// and the plugin (bin/plugin.js, Node). None of them is a position: the link never reads the car's location.
var DECK_STATS = [
  ['state', 'State'],
  ['battery', 'Battery'],
  ['range', 'Range'],
  ['speed', 'Speed'],
  ['setSpeed', 'Set speed'],
  ['speedLimit', 'Speed limit'],
  ['gear', 'Gear'],
  ['power', 'Power'],
  ['batteryVoltage', 'Battery volts'],
  ['batteryCurrent', 'Battery amps'],
  ['rearMotorPower', 'R motor power'],
  ['frontMotorPower', 'F motor power'],
  ['chargeStatus', 'Charging'],
  ['chargePower', 'Charge power'],
  ['energyAdded', 'Energy added'],
  ['toAdd', 'Still to add'],
  ['timeToFull', 'Time to full'],
  ['doneAt', 'Done at'],
  ['chargeLimit', 'Charge limit'],
  ['energyLeft', 'Energy left'],
  ['batteryTemp', 'Battery temp'],
  ['batteryInletTemp', 'Battery inlet'],
  ['powertrainInletTemp', 'PT inlet temp'],
  ['rearMotorTemp', 'R motor temp'],
  ['frontMotorTemp', 'F motor temp'],
  ['insideTemp', 'Inside temp'],
  ['outsideTemp', 'Outside temp'],
  ['tyreFL', 'Tyre FL'],
  ['tyreFR', 'Tyre FR'],
  ['tyreRL', 'Tyre RL'],
  ['tyreRR', 'Tyre RR'],
  ['lv12', '12 V battery'],
  ['lv12Current', '12 V current'],
  ['lv12Power', '12 V power'],
  ['lv12State', '12 V state'],
  ['odometer', 'Odometer'],
  ['software', 'Software']
];
// The values of a Wall Connector key (GET /api/v1/deck/wall-connector, "Wall Connector stats" in the docs): [id, label],
// the first is the default. Their own list: a Wall Connector is not a car's Now.
var DECK_WALL_CONNECTOR_STATS = [
  ['power', 'Power'],
  ['amps', 'Current'],
  ['volts', 'Voltage'],
  ['sessionEnergy', 'Session']
];
if (typeof window !== 'undefined') { window.DECK_STATS = DECK_STATS; window.DECK_WALL_CONNECTOR_STATS = DECK_WALL_CONNECTOR_STATS; }
if (typeof module !== 'undefined' && module.exports) module.exports = { DECK_STATS, DECK_WALL_CONNECTOR_STATS };
