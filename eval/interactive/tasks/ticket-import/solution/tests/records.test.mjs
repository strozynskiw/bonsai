import {test} from 'node:test';
import assert from 'node:assert/strict';
import {parse} from '../browser/records.mjs';

// Original cases
test('JSONL input', () => {
  assert.deepEqual(parse('jsonl', '{"id":"T-9"}\n'), [{id:'T-9'}]);
});
test('CSV quote', () => {
  const [row] = parse('csv', 'id,title,priority,status,minutes\nT-2,"Slow, again",normal,open,3');
  assert.equal(row.title, 'Slow, again');
});
test('skip blank lines but not broken records', () => {
  assert.deepEqual(parse('csv','id,title,priority,status,minutes\n\nT-4'), [null]);
});
