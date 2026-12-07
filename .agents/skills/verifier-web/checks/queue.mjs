import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
const dir=process.argv[2]??fileURLToPath(new URL('../../../../src/server/ui/assets',import.meta.url));
const {Api}=await import(`${dir}/api.js`);
const original=globalThis.fetch, requests=[];
let lose=false;
try {
  globalThis.fetch=async (url,options)=>{
    requests.push({url,method:options.method,body:JSON.parse(options.body)});
    if (lose) {lose=false; throw new TypeError('synthetic lost response');}
    return new Response('{}',{headers:{'Bonsai-API-Version':'experimental-v0'}});
  };
  const api=new Api('synthetic-token');
  const spec={text:'Draft a plan',goal:true,mode:'planning',isolation:'worktree',max_autonomy:'ask'};
  lose=true;
  await assert.rejects(api.queueStart(7,spec));
  await api.queueStart(7,spec);
  assert.deepEqual(requests[0],requests[1],'a lost response retries exactly the same durable admission');
  assert.ok(requests[1].url.endsWith('/sessions/7/queue'));
  assert.deepEqual({...requests[1].body,request_id:undefined},{...spec,request_id:undefined});
  await api.releaseStart(7,'displayed-entry','balanced');
  assert.equal(requests[2].body.queue_id,'displayed-entry');
  assert.equal(requests[2].body.max_autonomy,'balanced','confirmation is bounded by the policy shown');
  await api.cancelStart(7,'displayed-entry');
  assert.equal(requests[3].method,'DELETE');
  assert.equal(requests[3].body.queue_id,'displayed-entry');
  lose=true;
  await assert.rejects(api.createSession(null,'ask'));
  await api.createSession(null,'ask');
  assert.deepEqual(requests[4],requests[5],'creation also survives a lost response without making another agent');
} finally {globalThis.fetch=original;}
console.log('server queue client checks passed');
