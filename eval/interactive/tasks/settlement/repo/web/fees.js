'use strict';

function fee(net) {
  return 30 + Math.floor(net * 29 / 1000);
}

module.exports = { fee };
