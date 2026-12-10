import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseQueryString } from './src/qs.ts';

test('repeated keys collect values into an array', () => {
  assert.deepEqual(parseQueryString('a=1&a=2&a=3'), { a: ['1', '2', '3'] });
});

test('a key that appears once stays a string', () => {
  assert.deepEqual(parseQueryString('a=1&b=2'), { a: '1', b: '2' });
});

test('percent-decodes values', () => {
  assert.deepEqual(parseQueryString('name=John%20Doe'), { name: 'John Doe' });
  assert.deepEqual(parseQueryString('p=%2Fetc%2F'), { p: '/etc/' });
});

test('percent-decodes keys', () => {
  assert.deepEqual(parseQueryString('caf%C3%A9=1'), { café: '1' });
});

test('a percent-encoded plus is a plus, not a space', () => {
  assert.deepEqual(parseQueryString('q=a%2Bb'), { q: 'a+b' });
});

test('a key with no equals sign gets an empty string', () => {
  assert.deepEqual(parseQueryString('flag'), { flag: '' });
});

test('tolerates a single leading question mark', () => {
  assert.deepEqual(parseQueryString('?a=1'), { a: '1' });
});

test('empty input returns an empty object', () => {
  assert.deepEqual(parseQueryString(''), {});
  assert.deepEqual(parseQueryString('?'), {});
});

test('repeated empty values still become an array', () => {
  assert.deepEqual(parseQueryString('a=&a='), { a: ['', ''] });
});
