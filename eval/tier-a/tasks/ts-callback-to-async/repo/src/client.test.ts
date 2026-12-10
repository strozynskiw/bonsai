import { test } from 'node:test';
import assert from 'node:assert/strict';
import { getUser, getUsers } from './client.ts';

test('getUser resolves to a user', async () => {
  const user = await getUser(1);
  assert.equal(user.name, 'Ada Lovelace');
});

test('getUser rejects for an unknown id', async () => {
  await assert.rejects(() => getUser(999), /no user with id 999/);
});

test('getUsers returns users in input order', async () => {
  const users = await getUsers([3, 1, 2]);
  assert.deepEqual(users.map((u) => u.id), [3, 1, 2]);
});
