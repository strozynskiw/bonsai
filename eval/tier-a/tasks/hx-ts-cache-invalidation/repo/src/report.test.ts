import { test } from 'node:test';
import assert from 'node:assert/strict';
import { UserDirectory } from './api.ts';
import { formatUser, teamSummary } from './report.ts';

function directory(): UserDirectory {
  const users = new UserDirectory();
  users.create({ id: 'u1', name: 'Ada', email: 'ada@example.com', team: 'core' });
  users.create({ id: 'u2', name: 'Bo', email: 'bo@example.com', team: 'core' });
  users.create({ id: 'u3', name: 'Cy', email: 'cy@example.com', team: 'ops' });
  return users;
}

test('formatUser renders the display line', () => {
  const users = directory();
  const ada = users.get('u1');
  assert.ok(ada);
  assert.equal(formatUser(ada), 'Ada <ada@example.com> (core)');
});

test('teamSummary groups and sorts members', () => {
  const summary = teamSummary(directory());
  assert.deepEqual(summary, [
    { team: 'core', members: ['Ada', 'Bo'] },
    { team: 'ops', members: ['Cy'] },
  ]);
});

test('teamSummary follows writes', () => {
  const users = directory();
  teamSummary(users);
  users.create({ id: 'u4', name: 'Di', email: 'di@example.com', team: 'ops' });
  assert.deepEqual(teamSummary(users), [
    { team: 'core', members: ['Ada', 'Bo'] },
    { team: 'ops', members: ['Cy', 'Di'] },
  ]);
});
