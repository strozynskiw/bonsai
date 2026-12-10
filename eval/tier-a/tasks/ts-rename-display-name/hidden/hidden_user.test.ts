import { test } from 'node:test';
import assert from 'node:assert/strict';
import { User } from './src/user.ts';
import { save, displayNameFor, clear } from './src/repository.ts';
import { label, initials } from './src/format.ts';

test('displayName reads the name', () => {
  const user = new User(1, 'Ada Lovelace', 'ada@example.com');
  assert.equal(user.displayName, 'Ada Lovelace');
});

test('fullName still reads as an alias', () => {
  const user = new User(2, 'Grace Hopper', 'grace@example.com');
  assert.equal(user.fullName, 'Grace Hopper');
});

test('writing fullName updates displayName', () => {
  const user = new User(3, 'X', 'x@example.com');
  user.fullName = 'Alan Turing';
  assert.equal(user.displayName, 'Alan Turing');
});

test('writing displayName is visible through fullName', () => {
  const user = new User(4, 'X', 'x@example.com');
  user.displayName = 'Katherine Johnson';
  assert.equal(user.fullName, 'Katherine Johnson');
});

test('greet uses the renamed field', () => {
  const user = new User(5, 'Ada Lovelace', 'ada@example.com');
  user.displayName = 'Barbara Liskov';
  assert.equal(user.greet(), 'Hi, Barbara Liskov');
});

test('format and repository work through displayName', () => {
  const user = new User(6, 'Edsger Dijkstra', 'edsger@example.com');
  save(user);
  assert.equal(displayNameFor(6), 'Edsger Dijkstra');
  assert.equal(label(user), 'Edsger Dijkstra <edsger@example.com>');
  assert.equal(initials(user), 'ED');
  clear();
});
