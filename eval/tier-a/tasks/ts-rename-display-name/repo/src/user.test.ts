import { test } from 'node:test';
import assert from 'node:assert/strict';
import { User } from './user.ts';

test('fullName works for a user', () => {
  const user = new User(1, 'Ada Lovelace', 'ada@example.com');
  assert.equal(user.fullName, 'Ada Lovelace');
});

test('greet uses the name', () => {
  const user = new User(2, 'Grace Hopper', 'grace@example.com');
  assert.equal(user.greet(), 'Hi, Grace Hopper');
});
