import { test } from 'node:test';
import assert from 'node:assert/strict';
import { makeConfig } from './config.ts';

test('overrides apply only to the returned config', () => {
  const loud = makeConfig({ retries: 10 });
  assert.equal(loud.retries, 10);

  const quiet = makeConfig({});
  assert.equal(quiet.retries, 3);
});

test('keeps the other defaults', () => {
  const config = makeConfig({ retries: 1 });
  assert.equal(config.timeout, 5000);
  assert.equal(config.verbose, false);
});
