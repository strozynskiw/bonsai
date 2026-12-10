import type { Order, OrderEvent, OrderState } from './order.ts';
import { applyEvent, canApply } from './workflow.ts';

export interface Transition {
  orderId: string;
  from: OrderState;
  event: OrderEvent;
  to: OrderState;
}

/** Describe the move ``event`` would perform, or ``undefined`` if it cannot. */
export function planTransition(order: Order, event: OrderEvent): Transition | undefined {
  if (!canApply(order, event)) {
    return undefined;
  }
  const updated = applyEvent(order, event);
  return { orderId: order.id, from: order.state, event, to: updated.state };
}

/** Replay a sequence of events onto ``order``. */
export function replay(order: Order, events: OrderEvent[]): Order {
  return events.reduce((current, event) => applyEvent(current, event), order);
}
