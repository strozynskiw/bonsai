'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('../web/fees');

test('flat fee plus percentage', () => {
  assert.equal(fee(1000), 59);
  assert.equal(fee(2000), 88);
});

test('round up at half cents and cap the fee', () => {
  assert.equal(fee(2500), 103);
  assert.equal(fee(20), 20);
});
