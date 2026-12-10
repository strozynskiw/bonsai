import { test } from 'node:test';
import assert from 'node:assert/strict';
import { UserDirectory } from './api.ts';

function directory(): UserDirectory {
  const users = new UserDirectory();
  users.create({ id: 'u1', name: 'Ada', email: 'ada@example.com', team: 'core' });
  users.create({ id: 'u2', name: 'Bo', email: 'bo@example.com', team: 'core' });
  return users;
}

test('get returns a stored user', () => {
  const users = directory();
  assert.deepEqual(users.get('u1'), {
    id: 'u1',
    name: 'Ada',
    email: 'ada@example.com',
    team: 'core',
  });
  assert.equal(users.get('missing'), undefined);
});

test('findByEmail returns a stored user', () => {
  const users = directory();
  assert.equal(users.findByEmail('bo@example.com')?.id, 'u2');
  assert.equal(users.findByEmail('nobody@example.com'), undefined);
});

test('create validates duplicate ids', () => {
  const users = directory();
  assert.throws(
    () => users.create({ id: 'u1', name: 'Ada', email: 'other@example.com', team: 'core' }),
    /duplicate user/,
  );
});

test('update is visible through get', () => {
  const users = directory();
  users.get('u1');
  users.update('u1', { name: 'Ada Lovelace' });
  assert.equal(users.get('u1')?.name, 'Ada Lovelace');
});

test('delete removes the user from get', () => {
  const users = directory();
  users.get('u1');
  assert.equal(users.delete('u1'), true);
  assert.equal(users.get('u1'), undefined);
  assert.equal(users.get('u2')?.id, 'u2');
});

test('update keeps the recorded id and unknown ids fail', () => {
  const users = directory();
  const updated = users.update('u2', { team: 'ops' });
  assert.equal(updated.id, 'u2');
  assert.equal(updated.team, 'ops');
  assert.throws(() => users.update('missing', { team: 'ops' }), /unknown user/);
});

test('resetStats clears the counters but keeps entries warm', () => {
  const users = directory();
  users.get('u1');
  users.resetStats();
  users.get('u1');
  assert.deepEqual(users.stats(), { hits: 1, misses: 0 });
  assert.equal(users.cacheSize(), 1);
});
