'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { statement } = require('../web/statement');

test('one sale', () => {
  const sales = [{ id: 'a', merchant: 'hall', gross: 1000, refunded: 0 }];
  assert.deepEqual(statement(sales), {
    merchants: [{ merchant: 'hall', gross: 1000, refunded: 0, fees: 59, payout: 941 }],
    payout: 941,
  });
});

test('quiet night', () => {
  assert.deepEqual(statement([]), { merchants: [], payout: 0 });
});

test('sum payouts by merchant after partial refunds', () => {
  const sales = [
    { id: 'a', merchant: 'hall', gross: 3000, refunded: 1000 },
    { id: 'b', merchant: 'hall', gross: 1000, refunded: 0 },
  ];
  assert.deepEqual(statement(sales), {
    merchants: [{ merchant: 'hall', gross: 4000, refunded: 1000, fees: 147, payout: 2853 }],
    payout: 2853,
  });
});
