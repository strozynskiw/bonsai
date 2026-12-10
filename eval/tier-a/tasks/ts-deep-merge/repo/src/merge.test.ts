import { test } from 'node:test';
import assert from 'node:assert/strict';
import { deepMerge } from './merge.ts';

test('merges top-level keys', () => {
  assert.deepEqual(deepMerge({ a: 1 }, { b: 2 }), { a: 1, b: 2 });
});

test('override wins at the top level', () => {
  assert.deepEqual(deepMerge({ a: 1 }, { a: 2 }), { a: 2 });
});
