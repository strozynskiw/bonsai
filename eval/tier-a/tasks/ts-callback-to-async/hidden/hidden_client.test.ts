import { test } from 'node:test';
import assert from 'node:assert/strict';
import { getUser, getUsers } from './src/client.ts';

test('getUsers with empty ids resolves to an empty array', async () => {
  assert.deepEqual(await getUsers([]), []);
});

test('getUsers returns every user in order', async () => {
  const users = await getUsers([2, 1, 3]);
  assert.deepEqual(
    users.map((u) => u.name),
    ['Grace Hopper', 'Ada Lovelace', 'Alan Turing'],
  );
});

test('getUsers rejects when any id is unknown', async () => {
  await assert.rejects(() => getUsers([1, 999]), /no user with id 999/);
});

test('getUser rejects with an Error instance', async () => {
  await assert.rejects(
    () => getUser(404),
    (err: unknown) => err instanceof Error && /no user with id 404/.test(err.message),
  );
});
