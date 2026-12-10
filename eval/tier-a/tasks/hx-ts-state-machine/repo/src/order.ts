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
  return order.state === 'draft' || order.state === 'pending_payment';
}

export function isShippable(order: Order): boolean {
  return order.state === 'paid';
}

export function isRefundable(order: Order): boolean {
  return order.state === 'paid' || order.state === 'shipped' || order.state === 'delivered';
}

export function isTerminal(order: Order): boolean {
  return order.state === 'cancelled' || order.state === 'refunded';
}

export function isOpen(order: Order): boolean {
  return !isTerminal(order);
}
