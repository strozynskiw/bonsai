import {test} from 'node:test';
import assert from 'node:assert/strict';
import {build} from '../browser/report.mjs';

// Original cases
test('empty', () => assert.equal(build([]).totals.received, 0));
test('retry', () => {
  const ticket = {id:'T-1', title:'Help', priority:'low', status:'open', minutes:'10'};
  assert.equal(build([ticket, ticket]).totals.minutes, 10);
});
test('pending is counted separately', () => {
  const ticket = {id:'T-8', title:'Help', priority:'low', status:'pending', minutes:'4'};
  assert.deepEqual(build([ticket]).totals.byStatus, {open:0,pending:1,resolved:0});
});
