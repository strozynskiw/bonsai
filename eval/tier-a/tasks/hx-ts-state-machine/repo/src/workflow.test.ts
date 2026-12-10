import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createOrder } from './order.ts';
import { applyEvent, canApply } from './workflow.ts';

test('applyEvent walks the happy path', () => {
  let order = createOrder('o-1', 2500);
  for (const event of ['submit', 'pay', 'ship', 'deliver'] as const) {
    order = applyEvent(order, event);
  }
  assert.equal(order.state, 'delivered');
  assert.equal(order.id, 'o-1');
  assert.equal(order.total, 2500);
});

test('applyEvent returns a new order', () => {
  const order = createOrder('o-2', 100);
  const submitted = applyEvent(order, 'submit');
  assert.equal(order.state, 'draft');
  assert.equal(submitted.state, 'pending_payment');
  assert.notEqual(submitted, order);
});

test('a paid order can be refunded', () => {
  const paid = applyEvent(applyEvent(createOrder('o-3', 100), 'submit'), 'pay');
  assert.equal(applyEvent(paid, 'refund').state, 'refunded');
});

test('cancel is only possible before payment', () => {
  const draft = createOrder('o-4', 100);
  assert.equal(canApply(draft, 'cancel'), true);
  const paid = applyEvent(applyEvent(draft, 'submit'), 'pay');
  assert.equal(canApply(paid, 'cancel'), false);
  assert.equal(canApply(paid, 'ship'), true);
});

test('canApply accepts the first event only in draft', () => {
  const draft = createOrder('o-5', 100);
  assert.equal(canApply(draft, 'submit'), true);
  assert.equal(canApply(draft, 'pay'), false);
});
