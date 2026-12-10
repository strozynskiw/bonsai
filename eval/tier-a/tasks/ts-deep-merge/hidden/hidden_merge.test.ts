import { test } from 'node:test';
import assert from 'node:assert/strict';
import { deepMerge } from './src/merge.ts';

test('recursively merges nested objects', () => {
  assert.deepEqual(
    deepMerge({ a: { x: 1, y: 2 } }, { a: { y: 3 } }),
    { a: { x: 1, y: 3 } },
  );
});

test('merges more than one level deep', () => {
  assert.deepEqual(
    deepMerge({ a: { b: { c: 1, d: 2 } } }, { a: { b: { d: 9 } } }),
    { a: { b: { c: 1, d: 9 } } },
  );
});

test('replaces arrays instead of merging them', () => {
  assert.deepEqual(deepMerge({ list: [1, 2] }, { list: [3] }), { list: [3] });
});

test('replaces primitives outright', () => {
  assert.deepEqual(
    deepMerge({ a: 1, s: 'x', n: null }, { a: 2, s: 'y' }),
    { a: 2, s: 'y', n: null },
  );
});

test('a null override replaces the nested object', () => {
  const base: Record<string, unknown> = { a: { x: 1 } };
  const override: Record<string, unknown> = { a: null };
  assert.deepEqual(deepMerge(base, override), { a: null });
});

test('does not mutate either input', () => {
  const base = { a: { x: 1 }, list: [1] };
  const override = { a: { y: 2 }, list: [2] };
  deepMerge(base, override);
  assert.deepEqual(base, { a: { x: 1 }, list: [1] });
  assert.deepEqual(override, { a: { y: 2 }, list: [2] });
});
