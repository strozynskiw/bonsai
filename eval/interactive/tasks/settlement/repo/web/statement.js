'use strict';

const { fee } = require('./fees');

function statement(sales) {
  const merchants = sales.map(({ merchant, gross }) => {
    const fees = fee(gross);
    return { merchant, gross, refunded: 0, fees, payout: gross - fees };
  });
  const payout = merchants.reduce((sum, row) => sum + row.payout, 0);
  return { merchants, payout };
}

module.exports = { statement };
