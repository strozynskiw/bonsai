import { test } from 'node:test';
import assert from 'node:assert/strict';
import { applyBulk } from './bulk.ts';
import { planTransition, replay } from './history.ts';
import { createOrder } from './order.ts';
import { OrderService } from './service.ts';

test('applyBulk reports applied and skipped orders', () => {
  const service = new OrderService();
  service.create('a', 100);
  service.create('b', 200);
  service.submit('b');

  const results = applyBulk(service, [
    { id: 'a', event: 'submit' },
    { id: 'b', event: 'deliver' },
    { id: 'a', event: 'pay' },
  ]);

  assert.deepEqual(
    results.map((result) => result.applied),
    [true, false, true],
  );
  assert.equal(results[1].state, 'pending_payment');
  assert.equal(typeof results[1].error, 'string');
  assert.deepEqual(
    service.list().map((order) => order.state),
    ['paid', 'pending_payment'],
  );
});

test('planTransition describes an allowed move', () => {
  const order = createOrder('a', 10);
  assert.deepEqual(planTransition(order, 'submit'), {
    orderId: 'a',
    from: 'draft',
    event: 'submit',
    to: 'pending_payment',
  });
  assert.equal(planTransition(order, 'pay'), undefined);
});

test('replay folds a valid sequence', () => {
  const order = replay(createOrder('a', 10), ['submit', 'pay', 'ship']);
  assert.equal(order.state, 'shipped');
});
