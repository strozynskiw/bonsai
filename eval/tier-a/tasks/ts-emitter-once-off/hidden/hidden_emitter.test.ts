import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Emitter } from './src/emitter.ts';

test('once fires exactly once', () => {
  const emitter = new Emitter<string>();
  let count = 0;
  emitter.once(() => {
    count += 1;
  });
  emitter.emit('a');
  emitter.emit('b');
  emitter.emit('c');
  assert.equal(count, 1);
});

test('once still receives the payload', () => {
  const emitter = new Emitter<number>();
  let received = 0;
  emitter.once((n) => {
    received = n;
  });
  emitter.emit(42);
  emitter.emit(7);
  assert.equal(received, 42);
});

test('off removes an on listener', () => {
  const emitter = new Emitter<void>();
  let count = 0;
  const listener = () => {
    count += 1;
  };
  emitter.on(listener);
  emitter.off(listener);
  emitter.emit();
  assert.equal(count, 0);
});

test('off removes a once listener before it fires', () => {
  const emitter = new Emitter<void>();
  let count = 0;
  const listener = () => {
    count += 1;
  };
  emitter.once(listener);
  emitter.off(listener);
  emitter.emit();
  assert.equal(count, 0);
});

test('off is a no-op for an unknown listener', () => {
  const emitter = new Emitter<void>();
  let count = 0;
  const kept = () => {
    count += 1;
  };
  emitter.on(kept);
  emitter.off(() => {});
  emitter.emit();
  assert.equal(count, 1);
});

test('off removes only the most recent registration', () => {
  const emitter = new Emitter<void>();
  let count = 0;
  const listener = () => {
    count += 1;
  };
  emitter.on(listener);
  emitter.on(listener);
  emitter.off(listener);
  emitter.emit();
  assert.equal(count, 1);
});
