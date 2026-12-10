import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  ORDER_TRANSITIONS,
  InvalidTransitionError,
  OrderService,
  applyEvent,
  canApply,
  createOrder,
  describeOrder,
  isCancelable,
  isOpen,
  isRefundable,
  isShippable,
  isTerminal,
  openOrders,
} from './src/index.ts';
import type { Order, OrderEvent, OrderState } from './src/index.ts';

const STATES: OrderState[] = [
  'draft',
  'pending_payment',
  'paid',
  'shipped',
  'delivered',
  'cancelled',
  'refunded',
];

const EVENTS: OrderEvent[] = ['submit', 'pay', 'ship', 'deliver', 'cancel', 'refund'];

const PATHS: Record<OrderState, OrderEvent[]> = {
  draft: [],
  pending_payment: ['submit'],
  paid: ['submit', 'pay'],
  shipped: ['submit', 'pay', 'ship'],
  delivered: ['submit', 'pay', 'ship', 'deliver'],
  cancelled: ['cancel'],
  refunded: ['submit', 'pay', 'refund'],
};

const LABELS: Record<OrderState, string> = {
  draft: 'Draft',
  pending_payment: 'Awaiting payment',
  paid: 'Paid',
  shipped: 'Shipped',
  delivered: 'Delivered',
  cancelled: 'Cancelled',
  refunded: 'Refunded',
};

function orderIn(state: OrderState): Order {
  return PATHS[state].reduce(
    (order, event) => applyEvent(order, event),
    createOrder('probe', 500),
  );
}

function serviceCall(service: OrderService, id: string, event: OrderEvent): Order {
  switch (event) {
    case 'submit':
      return service.submit(id);
    case 'pay':
      return service.pay(id);
    case 'ship':
      return service.ship(id);
    case 'deliver':
      return service.deliver(id);
    case 'cancel':
      return service.cancel(id);
    case 'refund':
      return service.refund(id);
  }
}

function serviceIn(state: OrderState): OrderService {
  const service = new OrderService();
  service.create('probe', 500);
  for (const event of PATHS[state]) {
    serviceCall(service, 'probe', event);
  }
  return service;
}

function isInvalidTransitionError(error: unknown): boolean {
  assert.ok(error instanceof Error);
  assert.ok(error instanceof InvalidTransitionError);
  assert.equal((error as Error).name, 'InvalidTransitionError');
  return true;
}

test('the table has an entry for every state', () => {
  assert.deepEqual(Object.keys(ORDER_TRANSITIONS).sort(), [...STATES].sort());
});

test('the table holds the workflow rules', () => {
  const expected: Record<OrderState, Partial<Record<OrderEvent, OrderState>>> = {
    draft: { submit: 'pending_payment', cancel: 'cancelled' },
    pending_payment: { pay: 'paid', cancel: 'cancelled' },
    paid: { ship: 'shipped', refund: 'refunded' },
    shipped: { deliver: 'delivered', refund: 'refunded' },
    delivered: { refund: 'refunded' },
    cancelled: {},
    refunded: {},
  };
  for (const state of STATES) {
    assert.deepEqual({ ...ORDER_TRANSITIONS[state] }, expected[state], state);
  }
});

test('terminal states have no outgoing events', () => {
  assert.deepEqual({ ...ORDER_TRANSITIONS.cancelled }, {});
  assert.deepEqual({ ...ORDER_TRANSITIONS.refunded }, {});
});

test('applyEvent performs every allowed transition on a copy', () => {
  for (const state of STATES) {
    for (const event of EVENTS) {
      const target = ORDER_TRANSITIONS[state][event];
      if (target === undefined) {
        continue;
      }
      const original = orderIn(state);
      const updated = applyEvent(original, event);
      assert.equal(updated.state, target, `${state} + ${event}`);
      assert.equal(original.state, state, `${state} + ${event} mutated the input`);
      assert.notEqual(updated, original);
      assert.equal(updated.id, original.id);
      assert.equal(updated.total, original.total);
    }
  }
});

test('applyEvent throws for every disallowed pair', () => {
  for (const state of STATES) {
    for (const event of EVENTS) {
      if (ORDER_TRANSITIONS[state][event] !== undefined) {
        continue;
      }
      const order = orderIn(state);
      assert.throws(
        () => applyEvent(order, event),
        isInvalidTransitionError,
        `${state} + ${event}`,
      );
      assert.equal(order.state, state);
    }
  }
});

test('the error message names the state and the event', () => {
  const order = orderIn('delivered');
  try {
    applyEvent(order, 'cancel');
    assert.fail('expected InvalidTransitionError');
  } catch (error) {
    assert.ok(error instanceof InvalidTransitionError);
    assert.match(error.message, /delivered/);
    assert.match(error.message, /cancel/);
  }
});

test('canApply agrees with the table', () => {
  for (const state of STATES) {
    for (const event of EVENTS) {
      const order = orderIn(state);
      assert.equal(
        canApply(order, event),
        ORDER_TRANSITIONS[state][event] !== undefined,
        `${state} + ${event}`,
      );
    }
  }
});

test('the predicate helpers agree with the table', () => {
  for (const state of STATES) {
    const order = orderIn(state);
    const allowed = ORDER_TRANSITIONS[state];
    assert.equal(isCancelable(order), allowed.cancel !== undefined, `cancel ${state}`);
    assert.equal(isShippable(order), allowed.ship !== undefined, `ship ${state}`);
    assert.equal(isRefundable(order), allowed.refund !== undefined, `refund ${state}`);
    assert.equal(isTerminal(order), Object.keys(allowed).length === 0, `terminal ${state}`);
    assert.equal(isOpen(order), !isTerminal(order), `open ${state}`);
  }
});

test('describeOrder labels every state', () => {
  for (const state of STATES) {
    assert.equal(describeOrder(orderIn(state)), LABELS[state], state);
  }
});

test('openOrders keeps the orders that are not terminal', () => {
  const orders = [orderIn('draft'), orderIn('delivered'), orderIn('cancelled'), orderIn('refunded')];
  assert.deepEqual(
    openOrders(orders).map((order) => order.state),
    ['draft', 'delivered'],
  );
});

test('the service applies every allowed transition', () => {
  for (const state of STATES) {
    for (const event of EVENTS) {
      const target = ORDER_TRANSITIONS[state][event];
      if (target === undefined) {
        continue;
      }
      const service = serviceIn(state);
      const updated = serviceCall(service, 'probe', event);
      assert.equal(updated.state, target, `${state} + ${event}`);
      assert.equal(service.get('probe').state, target);
    }
  }
});

test('the service rejects disallowed transitions without touching the order', () => {
  for (const state of STATES) {
    for (const event of EVENTS) {
      if (ORDER_TRANSITIONS[state][event] !== undefined) {
        continue;
      }
      const service = serviceIn(state);
      assert.throws(
        () => serviceCall(service, 'probe', event),
        isInvalidTransitionError,
        `${state} + ${event}`,
      );
      assert.equal(service.get('probe').state, state, `${state} + ${event} changed the order`);
    }
  }
});

test('the service still reports unknown ids', () => {
  const service = new OrderService();
  assert.throws(() => service.get('missing'), /unknown order/);
});
