import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseQueryString } from './qs.ts';

test('parses simple key=value pairs', () => {
  assert.deepEqual(parseQueryString('a=1&b=2'), { a: '1', b: '2' });
});

test('a plus means a space', () => {
  assert.deepEqual(parseQueryString('q=hello+world'), { q: 'hello world' });
});
