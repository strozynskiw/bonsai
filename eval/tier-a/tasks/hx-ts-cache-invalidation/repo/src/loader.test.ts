import { test } from 'node:test';
import assert from 'node:assert/strict';
import { UserDirectory } from './api.ts';

function directory(): UserDirectory {
  const users = new UserDirectory();
  users.create({ id: 'u1', name: 'Ada', email: 'ada@example.com', team: 'core' });
  users.create({ id: 'u2', name: 'Bo', email: 'bo@example.com', team: 'core' });
  users.create({ id: 'u3', name: 'Cy', email: 'cy@example.com', team: 'ops' });
  return users;
}

test('repeated id lookups hit the cache', () => {
  const users = directory();
  assert.equal(users.get('u1')?.name, 'Ada');
  assert.equal(users.get('u1')?.name, 'Ada');
  assert.deepEqual(users.stats(), { hits: 1, misses: 1 });
});

test('different users are cached under different keys', () => {
  const users = directory();
  users.get('u1');
  users.get('u2');
  assert.deepEqual(users.stats(), { hits: 0, misses: 2 });
});

test('email lookups are cached', () => {
  const users = directory();
  assert.equal(users.findByEmail('ada@example.com')?.id, 'u1');
  assert.equal(users.findByEmail('ada@example.com')?.id, 'u1');
  assert.deepEqual(users.stats(), { hits: 1, misses: 1 });
});

test('the list is cached until a write happens', () => {
  const users = directory();
  assert.deepEqual(users.list().map((user) => user.id), ['u1', 'u2', 'u3']);
  assert.deepEqual(users.list().map((user) => user.id), ['u1', 'u2', 'u3']);
  users.create({ id: 'u4', name: 'Di', email: 'di@example.com', team: 'ops' });
  assert.deepEqual(users.list().map((user) => user.id), ['u1', 'u2', 'u3', 'u4']);
});
