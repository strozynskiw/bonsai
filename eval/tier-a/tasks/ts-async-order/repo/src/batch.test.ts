import { test } from 'node:test';
import assert from 'node:assert/strict';
import { runInOrder } from './batch.ts';

test('runs a single task', async () => {
  const results = await runInOrder([
    { name: 'a', run: async () => 'A' },
  ]);
  assert.deepEqual(results, ['A']);
});
