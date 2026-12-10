import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Emitter } from './emitter.ts';

test('on/emit deliver payloads', () => {
  const emitter = new Emitter<number>();
  const got: number[] = [];
  emitter.on((n) => got.push(n));
  emitter.emit(1);
  emitter.emit(2);
  assert.deepEqual(got, [1, 2]);
});
