import { isTerminal, type Order } from './order.ts';

/** A human readable label for the order's current state. */
export function describeOrder(order: Order): string {
  switch (order.state) {
    case 'draft':
      return 'Draft';
    case 'pending_payment':
      return 'Awaiting payment';
    case 'paid':
      return 'Paid';
    case 'shipped':
      return 'Shipped';
    case 'delivered':
      return 'Delivered';
    case 'cancelled':
      return 'Cancelled';
    case 'refunded':
      return 'Refunded';
    default:
      return 'Unknown';
  }
}

/** Orders that are still in flight, in the given order. */
export function openOrders(orders: Order[]): Order[] {
  return orders.filter((order) => !isTerminal(order));
}
