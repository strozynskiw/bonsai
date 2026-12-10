import { ORDER_TRANSITIONS } from './transitions.ts';

export type OrderState =
  | 'draft'
  | 'pending_payment'
  | 'paid'
  | 'shipped'
  | 'delivered'
  | 'cancelled'
  | 'refunded';

export type OrderEvent = 'submit' | 'pay' | 'ship' | 'deliver' | 'cancel' | 'refund';

export interface Order {
  id: string;
  total: number;
  state: OrderState;
}

export function createOrder(id: string, total: number): Order {
  return { id, total, state: 'draft' };
}

export function isCancelable(order: Order): boolean {
  return ORDER_TRANSITIONS[order.state].cancel !== undefined;
}

export function isShippable(order: Order): boolean {
  return ORDER_TRANSITIONS[order.state].ship !== undefined;
}

export function isRefundable(order: Order): boolean {
  return ORDER_TRANSITIONS[order.state].refund !== undefined;
}

export function isTerminal(order: Order): boolean {
  return Object.keys(ORDER_TRANSITIONS[order.state]).length === 0;
}

export function isOpen(order: Order): boolean {
  return !isTerminal(order);
}
