'use strict';

function fee(net) {
  return Math.min(net, 30 + Math.floor((net * 29 + 500) / 1000));
}

module.exports = { fee };
