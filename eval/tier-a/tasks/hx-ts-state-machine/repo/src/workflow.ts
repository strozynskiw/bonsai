import {
  isCancelable,
  isRefundable,
  isShippable,
  type Order,
  type OrderEvent,
  type OrderState,
} from './order.ts';

/** Whether ``event`` may be applied to an order in its current state. */
export function canApply(order: Order, event: OrderEvent): boolean {
  if (event === 'submit') {
    return order.state === 'draft';
  }
  if (event === 'pay') {
    return order.state === 'pending_payment';
  }
  if (event === 'ship') {
    return isShippable(order);
  }
  if (event === 'deliver') {
    return order.state === 'shipped';
  }
  if (event === 'cancel') {
    return isCancelable(order);
  }
  if (event === 'refund') {
    return isRefundable(order);
  }
  return false;
}

/** Apply ``event`` to ``order``. */
export function applyEvent(order: Order, event: OrderEvent): Order {
  if (!canApply(order, event)) {
    return order;
  }
  return { ...order, state: nextState(order.state, event) };
}

function nextState(state: OrderState, event: OrderEvent): OrderState {
  switch (state) {
    case 'draft':
      return event === 'cancel' ? 'cancelled' : 'pending_payment';
    case 'pending_payment':
      return event === 'cancel' ? 'cancelled' : 'paid';
    case 'paid':
      return event === 'ship' ? 'shipped' : 'refunded';
    case 'shipped':
      return event === 'deliver' ? 'delivered' : 'refunded';
    case 'delivered':
      return 'refunded';
    default:
      return state;
  }
}
