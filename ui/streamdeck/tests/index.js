'use strict';
// Entry point for `node --test ui/streamdeck/tests/`: Node 22 runs a directory given to --test as a module, which
// resolves to this file. It loads every *.test.js next to it; each registers its own tests.
const fs = require('fs');
const path = require('path');

for (const name of fs.readdirSync(__dirname).filter((n) => n.endsWith('.test.js')).sort()) require(path.join(__dirname, name));
