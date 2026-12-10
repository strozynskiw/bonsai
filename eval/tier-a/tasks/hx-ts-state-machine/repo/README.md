# order-workflow

Order state handling shared by the checkout and the admin tools.

- `src/order.ts` — order type, factory and the predicate helpers.
- `src/workflow.ts` — whether an event applies to an order, and the update itself.
- `src/service.ts` — `OrderService`, the in-memory store behind the API.
- `src/report.ts` — display labels and list filtering.

Run the tests with:

```sh
node --test
```
