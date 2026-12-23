// Agents, skills and MCP servers: the choices the pages make before the server
// has its say. The server refuses everything it does not trust by itself.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { commandWords, splitModel, joinModel, agentModel, withAbility, ABILITIES, libraryError } = await import(`${dir}/library.js`);

// A command line becomes a program and its arguments, never a shell line.
assert.deepEqual(commandWords('npx -y @modelcontextprotocol/server-filesystem ./docs'), ['npx', '-y', '@modelcontextprotocol/server-filesystem', './docs']);
assert.deepEqual(commandWords('  run  "two words" \'a "b"\' c\\ d "" '), ['run', 'two words', 'a "b"', 'c d', '']);
assert.deepEqual(commandWords('echo "a \\"b\\" \\n"'), ['echo', 'a "b" \\n']);
assert.deepEqual(commandWords('a; rm -rf $HOME && b | c'), ['a;', 'rm', '-rf', '$HOME', '&&', 'b', '|', 'c']);
assert.deepEqual(commandWords('   '), []);
assert.equal(commandWords('run "open'), null);

// Only the first colon separates the connection from the model.
assert.equal(splitModel(null), null);
const model = splitModel('openrouter:vendor/model:free', 'high');
assert.deepEqual(model, { provider_id: 'openrouter', model: 'vendor/model:free', reasoning: 'high' });
assert.deepEqual(joinModel(model), ['openrouter:vendor/model:free', 'high']);
assert.deepEqual(joinModel({ provider_id: 'a', model: 'b', reasoning: 'default' }), ['a:b', null]);
assert.deepEqual(joinModel(null), [null, null]);
assert.equal(agentModel(null), 'Same as chat');
assert.match(agentModel('openrouter:vendor/model:free', 'high'), /^model:free · /);

// An ability only touches its own tools, also ones this page does not know.
const run = ABILITIES.find(([id]) => id === 'run')[2];
assert.deepEqual(withAbility(['read', 'mcp__x__y', 'bash', 'terminal'], run, false), ['read', 'mcp__x__y']);
assert.deepEqual(withAbility(['read', 'bash'], run, true), ['read', 'bash', 'terminal']);
assert.ok(withAbility(null, run, true).includes('read'), 'an agent without a list can read everything');

// The reason a person can act on, and never a code where words exist.
assert.equal(libraryError({ code: 'invalid_server', detail: 'The address must use https.' }), 'The address must use https.');
assert.match(libraryError({ code: 'project_not_trusted' }), /not trusted/);
assert.match(libraryError({ code: 'odd' }), /odd/);
console.log('library checks passed');
