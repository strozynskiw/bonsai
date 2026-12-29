import {test} from 'node:test';
import assert from 'node:assert/strict';
import {render} from '../browser/view.mjs';

// Original cases
test('unsafe text', () => {
  const ticket = {id:'T-2', title:'<bad>', priority:'high', status:'open', minutes:4};
  const totals = {received:1, accepted:1, rejected:0, replayed:0, minutes:4,
    byStatus:{open:1, pending:0, resolved:0}};
  const html = render({tickets:[ticket], totals, errors:[]});
  assert.ok(html.includes('T-2'));
  assert.ok(html.includes('&lt;bad&gt;'));
});
