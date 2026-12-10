import type { OrderEvent, OrderState } from './order.ts';
import type { OrderService } from './service.ts';

export interface BulkRequest {
  id: string;
  event: OrderEvent;
}

export interface BulkResult {
  id: string;
  applied: boolean;
  state: OrderState;
  error?: string;
}

/**
 * Apply one event to several orders, reporting the outcome per order instead
 * of failing the whole batch.
 */
export function applyBulk(service: OrderService, requests: BulkRequest[]): BulkResult[] {
  const results: BulkResult[] = [];
  for (const request of requests) {
    try {
      const order = service.apply(request.id, request.event);
      results.push({ id: request.id, applied: true, state: order.state });
    } catch (error) {
      results.push({
        id: request.id,
        applied: false,
        state: service.get(request.id).state,
        error: (error as Error).message,
      });
    }
  }
  return results;
}
