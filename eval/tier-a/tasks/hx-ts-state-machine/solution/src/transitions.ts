import type { OrderEvent, OrderState } from './order.ts';

export type TransitionTable = Record<
  OrderState,
  Partial<Record<OrderEvent, OrderState>>
>;

/** The single source of truth for the order workflow. */
export const ORDER_TRANSITIONS: TransitionTable = {
  draft: { submit: 'pending_payment', cancel: 'cancelled' },
  pending_payment: { pay: 'paid', cancel: 'cancelled' },
  paid: { ship: 'shipped', refund: 'refunded' },
  shipped: { deliver: 'delivered', refund: 'refunded' },
  delivered: { refund: 'refunded' },
  cancelled: {},
  refunded: {},
};

export function nextState(
  state: OrderState,
  event: OrderEvent,
): OrderState | undefined {
  return ORDER_TRANSITIONS[state][event];
}

export class InvalidTransitionError extends Error {
  readonly state: OrderState;
  readonly event: OrderEvent;

  constructor(state: OrderState, event: OrderEvent) {
    super(`cannot apply ${event} to an order in state ${state}`);
    this.name = 'InvalidTransitionError';
    this.state = state;
    this.event = event;
  }
}
