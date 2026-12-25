# API

`GET /orders/{id}` returns `{"id": 1, "customer_ref": "A-1", "total": 10}`.
Webhooks are signed over the text `customer_ref=A-1&total=10`.
