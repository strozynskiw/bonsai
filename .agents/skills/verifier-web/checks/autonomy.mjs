import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
const dir=process.argv[2]??fileURLToPath(new URL('../../../../src/server/ui/assets',import.meta.url));
const {Api}=await import(`${dir}/api.js`);
const {isHeld,boardColumns}=await import(dir + '/mission.js');
const entry={id:1,text:'Work',goal:false,autonomy:'ask',queued_at_ms:1,state:'queued'};
const summary={id:1,autonomy:'ask',cost_micros:0,updated_at_ms:Date.now()};
assert.equal(isHeld(entry),false);
const held=boardColumns([{...summary,autonomy:'balanced'}],[{...entry,state:'held',reason:'autonomy_changed'}],{}, {level:'ask'}).columns.running[0];
assert.equal(held.held,true);
assert.equal(held.heldLevel,'balanced');
assert.equal(held.reason,'autonomy_changed');
const original=globalThis.fetch, requests=[];
try {
  globalThis.fetch=async (url,options)=>{
    requests.push({url,body:options.body&&JSON.parse(options.body)});
    return new Response('{}',{headers:{'Bonsai-API-Version':'experimental-v0'}});
  };
  const api=new Api('synthetic-token');
  await api.createSession(null,'ask');
  assert.equal(requests[0].body.autonomy,'ask');
  await api.createSession({provider_id:'mock',model:'test'},'balanced');
  assert.equal(requests[1].body.autonomy,'balanced');
  assert.equal(requests[1].body.model,'test');
  await api.autonomy(7); assert.ok(requests[2].url.endsWith('/sessions/7/autonomy'));
  await api.setAutonomy('conservative',7);
  assert.ok(requests[3].url.endsWith('/sessions/7/autonomy'));
  assert.equal(requests[3].body.level,'conservative');
  await api.message(7,'Start','ask'); assert.equal(requests[4].body.max_autonomy,'ask');
  await api.message(7,'Ordinary message'); assert.equal('max_autonomy' in requests[5].body,false);
  await api.autonomy(); assert.ok(requests[6].url.endsWith('/autonomy'));
} finally {globalThis.fetch=original;}
console.log('per-agent autonomy checks passed');
