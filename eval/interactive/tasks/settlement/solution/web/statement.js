'use strict';

const { fee } = require('./fees');

function statement(sales) {
  const groups = new Map();
  let payout = 0;
  for (const { merchant, gross, refunded } of sales) {
    const row = groups.get(merchant) || { merchant, gross: 0, refunded: 0, fees: 0, payout: 0 };
    const net = gross - refunded;
    const cost = fee(net);
    row.gross += gross;
    row.refunded += refunded;
    row.fees += cost;
    row.payout += net - cost;
    payout += net - cost;
    groups.set(merchant, row);
  }
  const merchants = Array.from(groups.keys()).sort().map(key => groups.get(key));
  return { merchants, payout };
}

module.exports = { statement };
