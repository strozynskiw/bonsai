import type { Order, OrderEvent } from './order.ts';
import { InvalidTransitionError, nextState } from './transitions.ts';

export { InvalidTransitionError } from './transitions.ts';

/** Whether ``event`` may be applied to an order in its current state. */
export function canApply(order: Order, event: OrderEvent): boolean {
  return nextState(order.state, event) !== undefined;
}

/** Apply ``event`` to ``order``, throwing when the transition is not allowed. */
export function applyEvent(order: Order, event: OrderEvent): Order {
  const state = nextState(order.state, event);
  if (state === undefined) {
    throw new InvalidTransitionError(order.state, event);
  }
  return { ...order, state };
}
