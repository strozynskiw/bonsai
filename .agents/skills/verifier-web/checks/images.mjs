import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const {ImageDrafts, attachmentError, attachmentPolicy, MAX_IMAGE_BYTES, MAX_MESSAGE_IMAGE_BYTES} = await import(`${dir}/image-drafts.js`);
const {canSendMessage} = await import(`${dir}/chat.js`);
const {emptySession, applySnapshot, applyEvent, prependTranscript} = await import(`${dir}/store.js`);
const {Api} = await import(`${dir}/api.js`);
const file = (name = 'screen.png', size = 100, type = 'image/png') => ({name, size, type});
assert.match(attachmentError([file('x', MAX_IMAGE_BYTES + 1)]), /5 MB/);
assert.match(attachmentError([file('x', 1, 'image/svg+xml')]), /PNG/);
assert.match(attachmentError(Array.from({length: 5}, () => file())), /four/);
assert.match(attachmentError([file('x', MAX_IMAGE_BYTES), file('y', MAX_IMAGE_BYTES), file('z', 1)]), /10 MB/);
assert.equal(MAX_MESSAGE_IMAGE_BYTES, MAX_IMAGE_BYTES * 2);
assert.equal(attachmentPolicy([], false), '');
assert.match(attachmentPolicy([{data:'AAAA'}], false), /model/);
assert.equal(canSendMessage({selected:true,text:'',images:1}), true);
assert.equal(canSendMessage({selected:true,text:'',images:1,imagesReady:false}), false);

const reads = [], revoked = [];
const drafts = new ImageDrafts(() => {}, () => new Promise((resolve, reject) => reads.push({resolve, reject})), {
  createObjectURL: file => `blob:${file.name}`, revokeObjectURL: url => revoked.push(url),
});
const first = drafts.add(1, [file('first.png')]);
const firstKey = drafts.list(1)[0].key;
assert.match(attachmentPolicy(drafts.list(1), true), /Preparing/);
const second = drafts.add(2, [file('second.png')]);
assert.deepEqual([...drafts.ids()], [1, 2], 'preparing images already count as drafts');
drafts.remove(1, [firstKey]);
reads[0].resolve('first-data'); reads[1].resolve('second-data');
await Promise.all([first, second]);
assert.equal(drafts.list(1).length, 0, 'removing an in-flight image never resurrects it');
assert.deepEqual([...drafts.ids()], [2]);
assert.equal(drafts.list(2)[0].data, 'second-data', 'async reads stay in the originating session');
assert.deepEqual(revoked, ['blob:first.png']);
const kept = drafts.list(2)[0];
const newer = drafts.add(2, [file('newer.png')]); reads[2].resolve('newer-data'); await newer;
drafts.remove(2, [kept.key]);
assert.equal(drafts.list(2)[0].name, 'newer.png', 'receipt acknowledgement removes only submitted images');
const bad = drafts.add(3, [file()]); reads[3].reject(new Error('read failed')); await bad;
assert.match(attachmentPolicy(drafts.list(3), true), /failed/);

const image = {id:'a'.repeat(64),name:'screen <script>.png',mime_type:'image/png',byte_len:100,width:32,height:16};
const session = applySnapshot(emptySession(1), {supports_images:true,transcript:[{type:'user_image_message',data:{text:'Inspect',images:[image]}}]});
assert.deepEqual(session.items[0].images, [image]);
assert.equal(session.supportsImages, true);
applyEvent(session, {kind:'user_message',text:'',images:[image]});
assert.deepEqual(session.items[1].images, [image]);
applyEvent(session, {kind:'followup_message',message:{run_id:'r',request_id:'f',text:'Also',images:[image],state:'queued'}});
applyEvent(session, {kind:'user_message',run_id:'r',request_id:'f',text:'Also',images:[image],delivery:'delivered'});
assert.equal(session.items.length, 3);
assert.deepEqual(session.items[2].images, [image]);
prependTranscript(session, [{type:'user_image_message',data:{text:'Older',images:[image]}}], 0);
assert.deepEqual(session.items[0].images, [image]);

const originalFetch = globalThis.fetch, requests = [];
try {
  let lose = true;
  globalThis.fetch = async (url, options) => {
    requests.push({url, options, body:options.body && JSON.parse(options.body)});
    if (lose) { lose = false; throw new TypeError('response lost'); }
    return new Response(JSON.stringify({state:'accepted'}), {headers:{'Bonsai-API-Version':'experimental-v0'}});
  };
  const api = new Api('synthetic-test-token');
  const images = [{key:'draft-1',name:'screen.png',mimeType:'image/png',data:'AAAA'}];
  await assert.rejects(api.message(1, '', null, images));
  await api.message(1, '', null, [...images]);
  assert.equal(requests[0].body.request_id, requests[1].body.request_id, 'uncertain image sends retain their receipt');
  assert.deepEqual(requests[0].body.images, [{name:'screen.png',mime_type:'image/png',data_base64:'AAAA'}]);
  assert.equal('key' in requests[0].body.images[0], false);
  lose = true;
  await assert.rejects(api.message(1, '', null, images));
  await api.message(1, '', null, [{...images[0],key:'draft-2'}]);
  assert.notEqual(requests[2].body.request_id, requests[3].body.request_id, 'changed attachments start a distinct intent');
  const spec = {text:'', mode:'coding', max_autonomy:'ask'};
  lose = true;
  await assert.rejects(api.queueStart(2, spec, images));
  await api.queueStart(2, spec, images);
  assert.deepEqual(requests[4].body.images, requests[0].body.images, 'first turns send the same image wire format');
  assert.equal(requests[4].body.request_id, requests[5].body.request_id);
  await api.mentions(null, 'src/car');
  assert.ok(requests.at(-1).url.endsWith('/v0/mentions?q=src%2Fcar'));
  await api.mentions(7, 'car');
  assert.ok(requests.at(-1).url.endsWith('/sessions/7/mentions?q=car'));
  globalThis.fetch = async (url, options) => {
    assert.ok(!url.includes('synthetic-test-token'));
    assert.equal(options.headers.Authorization, 'Bearer synthetic-test-token');
    assert.equal(options.redirect, 'error');
    return new Response(new Uint8Array([1,2]), {headers:{'Bonsai-API-Version':'experimental-v0','Content-Type':'image/png'}});
  };
  assert.equal((await api.image(1, image.id)).type, 'image/png');
  await assert.rejects(api.image(1, '../other'));
} finally { globalThis.fetch = originalFetch; }
console.log('image limits, isolated drafts, receipt identity, replay and authenticated fetching passed');

// Draft rows: a removal keeps the keyboard in the list and leaves no old row.
{
  const oldDocument = globalThis.document;
  class Node {
    constructor(tag) { this.tag = tag; this.children = []; this.dataset = {}; this.classList = {toggle() {}}; }
    append(...nodes) { for (const node of nodes) { node.parent = this; this.children.push(node); } }
    remove() { this.parent.children.splice(this.parent.children.indexOf(this), 1); }
    contains(node) { return node === this || this.children.some(child => child.contains(node)); }
    all() { return this.children.flatMap(child => [child, ...child.all()]); }
    querySelectorAll(name) { return this.all().filter(node => `.${node.className}` === name); }
    querySelector(name) { return this.querySelectorAll(name)[0]; }
    closest() { return this.parent; }
    setAttribute(name, value) { this[name] = value; }
    addEventListener(type, handler) { this[type] = handler; }
    focus() { document.activeElement = this; }
  }
  try {
    globalThis.document = {createElement: tag => new Node(tag), activeElement: null};
    const {renderImageDrafts} = await import(`${dir}/attachments.js`);
    const form = new Node('form'), container = new Node('div'), attach = new Node('button');
    attach.className = 'attach-image'; form.append(container, attach);
    let images = ['a', 'b', 'c', 'd'].map(key => ({key, name: key + '.png', data: 'x', byteLength: 2048}));
    const show = () => renderImageDrafts(container, images, key => { images = images.filter(i => i.key !== key); show(); });
    const names = () => container.children.map(row => row.dataset.key).join('');
    const press = () => document.activeElement.click();
    show();
    container.querySelectorAll('.image-remove')[1].focus();
    press();
    assert.deepEqual([names(), document.activeElement['aria-label']], ['acd', 'Remove image c.png']);
    press(); press();
    assert.deepEqual([names(), document.activeElement['aria-label']], ['a', 'Remove image a.png']);
    press();
    assert.deepEqual([names(), document.activeElement, container.hidden], ['', attach, true]);
    images = ['e', 'f', 'g', 'h'].map(key => ({key, name: key, data: 'x', byteLength: 1}));
    show(); images = []; show();
    assert.equal(names(), '', 'sending removes every preview');
    assert.equal(document.activeElement, attach, 'only a removal in the list moves the focus');
  } finally { globalThis.document = oldDocument; }
}
