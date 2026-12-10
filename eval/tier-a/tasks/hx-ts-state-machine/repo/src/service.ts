import { createOrder, type Order, type OrderEvent, type OrderState } from './order.ts';
import { applyEvent, canApply } from './workflow.ts';

const SERVICE_EVENTS: Record<OrderState, OrderEvent[]> = {
  draft: ['submit', 'cancel'],
  pending_payment: ['pay', 'cancel'],
  paid: ['ship', 'refund'],
  shipped: ['deliver', 'refund'],
  delivered: ['refund'],
  cancelled: [],
  refunded: [],
};

export class OrderService {
  private readonly orders: Map<string, Order> = new Map();

  create(id: string, total: number): Order {
    const order = createOrder(id, total);
    this.orders.set(id, order);
    return order;
  }

  get(id: string): Order {
    const order = this.orders.get(id);
    if (order === undefined) {
      throw new Error(`unknown order: ${id}`);
    }
    return order;
  }

  list(): Order[] {
    return [...this.orders.values()];
  }

  submit(id: string): Order {
    return this.transition(id, 'submit');
  }

  apply(id: string, event: OrderEvent): Order {
    return this.transition(id, event);
  }

  pay(id: string): Order {
    return this.transition(id, 'pay');
  }

  ship(id: string): Order {
    return this.transition(id, 'ship');
  }

  deliver(id: string): Order {
    return this.transition(id, 'deliver');
  }

  cancel(id: string): Order {
    return this.transition(id, 'cancel');
  }

  refund(id: string): Order {
    return this.transition(id, 'refund');
  }

  private transition(id: string, event: OrderEvent): Order {
    const order = this.get(id);
    if (!SERVICE_EVENTS[order.state].includes(event) || !canApply(order, event)) {
      throw new Error(`cannot ${event} an order in state ${order.state}`);
    }
    const updated = applyEvent(order, event);
    this.orders.set(id, updated);
    return updated;
  }
}
