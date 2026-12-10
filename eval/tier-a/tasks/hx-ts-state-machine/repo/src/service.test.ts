import { test } from 'node:test';
import assert from 'node:assert/strict';
import { describeOrder, openOrders } from './report.ts';
import { OrderService } from './service.ts';

test('the service drives an order through its lifecycle', () => {
  const service = new OrderService();
  service.create('a', 9900);
  assert.equal(service.submit('a').state, 'pending_payment');
  assert.equal(service.pay('a').state, 'paid');
  assert.equal(service.ship('a').state, 'shipped');
  assert.equal(service.deliver('a').state, 'delivered');
  assert.equal(service.refund('a').state, 'refunded');
  assert.equal(service.get('a').state, 'refunded');
});

test('list keeps creation order', () => {
  const service = new OrderService();
  service.create('a', 1);
  service.create('b', 2);
  assert.deepEqual(service.list().map((order) => order.id), ['a', 'b']);
});

test('a draft order can be cancelled', () => {
  const service = new OrderService();
  service.create('a', 100);
  assert.equal(service.cancel('a').state, 'cancelled');
});

test('unknown ids are reported', () => {
  const service = new OrderService();
  assert.throws(() => service.get('nope'), /unknown order/);
});

test('describeOrder labels the pending state', () => {
  assert.equal(describeOrder({ id: 'x', total: 1, state: 'pending_payment' }), 'Awaiting payment');
});

test('openOrders drops terminal orders', () => {
  const service = new OrderService();
  service.create('a', 1);
  service.create('b', 2);
  service.cancel('b');
  assert.deepEqual(openOrders(service.list()).map((order) => order.id), ['a']);
});
