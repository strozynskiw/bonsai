'use strict';

const { readFileSync } = require('node:fs');
const { statement } = require('./web/statement');

const { sales } = JSON.parse(readFileSync(0, 'utf8'));
console.log(JSON.stringify(statement(sales)));
