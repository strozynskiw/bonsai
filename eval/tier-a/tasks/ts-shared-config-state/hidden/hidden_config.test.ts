import { test } from 'node:test';
import assert from 'node:assert/strict';
import { makeConfig, type AppConfig } from './src/config.ts';
import { createServer } from './src/server.ts';

test('a later no-override config is not polluted by an earlier one', () => {
  const first = makeConfig({ retries: 9, verbose: true });
  const second = makeConfig({});
  assert.equal(first.retries, 9);
  assert.equal(second.retries, 3);
  assert.equal(second.timeout, 5000);
  assert.equal(second.verbose, false);
});

test('does not mutate the overrides object', () => {
  const overrides: Partial<AppConfig> = { retries: 7 };
  makeConfig(overrides);
  assert.deepEqual(overrides, { retries: 7 });
});

test('mutating a returned config does not affect later configs', () => {
  const config = makeConfig({});
  config.timeout = 1;
  config.retries = 0;
  const next = makeConfig({});
  assert.equal(next.timeout, 5000);
  assert.equal(next.retries, 3);
});

test('createServer also gets fresh defaults', () => {
  const first = createServer({ retries: 20 });
  const second = createServer({});
  assert.equal(first.config.retries, 20);
  assert.equal(second.config.retries, 3);
});
