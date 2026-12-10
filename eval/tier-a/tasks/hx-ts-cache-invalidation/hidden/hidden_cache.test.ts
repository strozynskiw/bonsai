import { test } from 'node:test';
import assert from 'node:assert/strict';
import { UserDirectory } from './src/index.ts';
import type { User } from './src/index.ts';

function directory(): UserDirectory {
  const users = new UserDirectory();
  users.create({ id: 'u1', name: 'Ada', email: 'ada@example.com', team: 'core' });
  users.create({ id: 'u2', name: 'Bo', email: 'bo@example.com', team: 'core' });
  users.create({ id: 'u3', name: 'Cy', email: 'cy@example.com', team: 'ops' });
  return users;
}

function ids(users: User[]): string[] {
  return users.map((user) => user.id);
}

test('a rename reaches get, findByEmail and list', () => {
  const users = directory();
  users.get('u1');
  users.findByEmail('ada@example.com');
  users.list();

  users.update('u1', { name: 'Zed' });

  assert.equal(users.get('u1')?.name, 'Zed');
  assert.equal(users.findByEmail('ada@example.com')?.name, 'Zed');
  assert.deepEqual(
    users.list().map((user) => user.name),
    ['Bo', 'Cy', 'Zed'],
  );
});

test('a team change reaches the list', () => {
  const users = directory();
  users.list();
  users.update('u1', { team: 'ops' });
  assert.equal(users.list().find((user) => user.id === 'u1')?.team, 'ops');
});

test('an email change moves every lookup', () => {
  const users = directory();
  users.get('u1');
  users.findByEmail('ada@example.com');
  users.list();

  users.update('u1', { email: 'ada@new.example' });

  assert.equal(users.findByEmail('ada@example.com'), undefined);
  assert.equal(users.findByEmail('ada@new.example')?.id, 'u1');
  assert.equal(users.get('u1')?.email, 'ada@new.example');
  assert.equal(
    users.list().find((user) => user.id === 'u1')?.email,
    'ada@new.example',
  );
});

test('an email change replaces a cached not-found result', () => {
  const users = directory();
  assert.equal(users.findByEmail('fresh@example.com'), undefined);

  users.update('u2', { email: 'fresh@example.com' });

  assert.equal(users.findByEmail('fresh@example.com')?.id, 'u2');
  assert.equal(users.findByEmail('bo@example.com'), undefined);
});

test('chained email changes drop each intermediate lookup', () => {
  const users = directory();
  users.findByEmail('ada@example.com');

  users.update('u1', { email: 'mid@example.com' });
  users.update('u1', { email: 'final@example.com' });

  assert.equal(users.findByEmail('ada@example.com'), undefined);
  assert.equal(users.findByEmail('mid@example.com'), undefined);
  assert.equal(users.findByEmail('final@example.com')?.id, 'u1');
});

test('delete drops the id, email and list entries', () => {
  const users = directory();
  users.get('u1');
  users.findByEmail('ada@example.com');
  users.list();

  assert.equal(users.delete('u1'), true);

  assert.equal(users.get('u1'), undefined);
  assert.equal(users.findByEmail('ada@example.com'), undefined);
  assert.deepEqual(ids(users.list()), ['u2', 'u3']);
});

test('delete then recreate the same id and email', () => {
  const users = directory();
  users.get('u1');
  users.findByEmail('ada@example.com');
  users.list();

  users.delete('u1');
  users.create({ id: 'u1', name: 'Ada II', email: 'ada@example.com', team: 'core' });

  assert.equal(users.get('u1')?.name, 'Ada II');
  assert.equal(users.findByEmail('ada@example.com')?.name, 'Ada II');
  assert.deepEqual(
    users.list().map((user) => user.name),
    ['Ada II', 'Bo', 'Cy'],
  );
});

test('create replaces cached not-found results', () => {
  const users = directory();
  users.get('u4');
  users.findByEmail('di@example.com');
  users.list();

  users.create({ id: 'u4', name: 'Di', email: 'di@example.com', team: 'ops' });

  assert.equal(users.get('u4')?.name, 'Di');
  assert.equal(users.findByEmail('di@example.com')?.id, 'u4');
  assert.deepEqual(ids(users.list()), ['u1', 'u2', 'u3', 'u4']);
});

test('an unrelated user stays cached after a write', () => {
  const users = directory();
  users.get('u2');
  users.resetStats();

  users.update('u1', { name: 'Zed' });
  users.get('u2');

  assert.deepEqual(users.stats(), { hits: 1, misses: 0 });
});

test('deleting an unknown id keeps other entries warm', () => {
  const users = directory();
  users.get('u2');
  users.resetStats();

  assert.equal(users.delete('missing'), false);
  users.get('u2');

  assert.deepEqual(users.stats(), { hits: 1, misses: 0 });
});

test('repeated reads after a write still hit the cache', () => {
  const users = directory();
  users.update('u1', { name: 'Zed' });
  users.get('u1');
  users.findByEmail('ada@example.com');
  users.resetStats();

  users.get('u1');
  users.findByEmail('ada@example.com');

  assert.deepEqual(users.stats(), { hits: 2, misses: 0 });
});
