import { test } from 'node:test';
import assert from 'node:assert/strict';
import { runInOrder } from './src/batch.ts';

function delayed(ms: number, value: string): () => Promise<string> {
  return () => new Promise((resolve) => setTimeout(() => resolve(value), ms));
}

test('awaits every task and returns all results', async () => {
  const results = await runInOrder([
    { name: 'slow', run: delayed(20, 'slow') },
    { name: 'fast', run: delayed(1, 'fast') },
    { name: 'mid', run: delayed(10, 'mid') },
  ]);
  assert.deepEqual(results, ['slow', 'fast', 'mid']);
});

test('preserves input order when tasks finish out of order', async () => {
  const results = await runInOrder([
    { name: 'b', run: delayed(25, 'B') },
    { name: 'a', run: delayed(0, 'A') },
    { name: 'c', run: delayed(5, 'C') },
  ]);
  assert.deepEqual(results, ['B', 'A', 'C']);
});

test('empty input returns an empty array', async () => {
  assert.deepEqual(await runInOrder([]), []);
});
