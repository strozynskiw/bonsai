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

  // Even an identical queue entry belongs to a specific session and policy.
  const submit=async (id,policy)=>{
    lose=true;
    await assert.rejects(api.releaseStart(id,'entry',policy));
    return requests.at(-1).body.request_id;
  };
  const entry=await submit(7,'ask');
  assert.notEqual(await submit(8,'ask'),entry);
  assert.notEqual(await submit(7,'balanced'),entry);
  assert.equal(await submit(7,'ask'),entry);

  // Two overlapping submissions share an ID. A late reply for that pair
  // must not forget a later admission whose response was lost.
  for (const status of [200,400,409]) {
    const calls=[];
    globalThis.fetch=(url,options)=>new Promise((resolve,reject)=>{
      calls.push({id:JSON.parse(options.body).request_id,reject,reply:(code=200)=>resolve(
        new Response('{}',{status:code,headers:{'Bonsai-API-Version':'experimental-v0'}}))});
    });
    const send=status===409 ? ()=>api.runChecks(7) : ()=>api.queueStart(7,spec);
    const first=send();
    const duplicate=send();
    assert.equal(calls[0].id,calls[1].id);
    calls[0].reply();
    await first;
    const next=send();
    assert.notEqual(calls[2].id,calls[1].id);
    calls[1].reply(status);
    if (status===200) await duplicate;
    else await assert.rejects(duplicate,error=>error.status===status);
    calls[2].reject(new TypeError('response lost after admission'));
    await assert.rejects(next);
    const retry=send();
    calls[3].reply();
    await retry;
    assert.equal(calls[3].id,calls[2].id,'an older response must not clear the new retry ID');
  }

  // Fetch resolves when the headers arrive. A truncated 2xx body or a
  // different protocol version cannot confirm admission of the request.
  for (const send of [
    () => api.createSession(null, 'ask'),
    () => api.queueStart(7, spec),
    () => api.message(7, 'Inspect the changes'),
  ]) {
    for (const [status, body, version, code] of [
      [201, '{"session_id":', 'experimental-v0', 'incomplete_response'],
      [202, 'not JSON', 'experimental-v0', 'incomplete_response'],
      [202, '{}', 'unsupported', 'api_version_mismatch'],
      [400, '{"error":{"code":"bad_session"}}', 'experimental-v0', 'bad_session'],
      [400, '{', 'experimental-v0', 'http_400'],
    ]) {
      const ids = [];
      globalThis.fetch = async (_, options) => {
        ids.push(JSON.parse(options.body).request_id);
        return ids.length === 1
          ? new Response(body, {status, headers: {'Bonsai-API-Version': version}})
          : new Response('{}', {headers: {'Bonsai-API-Version': 'experimental-v0'}});
      };
      await assert.rejects(send(), {status, code});
      await send();
      await send();
      assert.ok(ids[0]);
      assert.equal(ids[0] === ids[1], status < 400, code);
      assert.notEqual(ids[1], ids[2], 'a confirmed request must release its ID');
    }
  }

  // Streams and downloads have non-JSON success bodies but use the same
  // version header, transport restrictions and structured errors.
  for (const get of [
    () => api.events(7, {lastEventId:'cursor'}),
    () => api.exportSession(7, 'json'),
  ]) {
    globalThis.fetch = async () => new Response('body');
    await assert.rejects(get(), {code:'api_version_mismatch'});
    globalThis.fetch = async () => new Response('{"error":{"code":"scope_denied"}}',
      {status:403,headers:{'Bonsai-API-Version':'experimental-v0'}});
    await assert.rejects(get(), {status:403,code:'scope_denied'});
  }
  globalThis.fetch = async (url, options) => {
    assert.equal(options.cache, 'no-store');
    assert.equal(options.redirect, 'error');
    assert.equal(options.headers.Authorization, 'Bearer synthetic-token');
    if (url.endsWith('/events')) {
      assert.equal(options.headers.Accept, 'text/event-stream');
      assert.equal(options.headers['Last-Event-ID'], 'cursor');
    }
    return new Response('payload', {headers:{'Bonsai-API-Version':'experimental-v0'}});
  };
  assert.equal(await new Response(await api.events(7, {lastEventId:'cursor'})).text(), 'payload');
  assert.equal(await (await api.exportSession(7, 'json')).blob.text(), 'payload');
} finally {globalThis.fetch=original;}
console.log('server queue client checks passed');
