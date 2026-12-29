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
test('keep both lists even with no tickets', () => {
  const totals = {received:0, accepted:0, rejected:0, replayed:0, minutes:0,
    byStatus:{open:0, pending:0, resolved:0}};
  assert.equal(render({tickets:[], errors:[], totals}),
    '<p>0 accepted, 0 rejected, 0 replayed, 0 min</p><ol></ol><ul></ul>');
});
