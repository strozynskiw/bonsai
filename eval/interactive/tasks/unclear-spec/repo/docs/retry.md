# Retrying calls

`retry(call, sleep)` runs `call()` and returns its result. A `TransientError`
is retried up to three times, any other exception is raised at once. When the
last attempt fails too, its error is raised.

Before each retry it waits, by calling `sleep(seconds)`:

| Attempt | Waits before it |
| ------- | --------------- |
| 1       | nothing         |
| 2       | 1 s             |
| 3       | 2 s             |
| 4       | 4 s             |
| 5       | 8 s             |

A `TransientError` can carry `retry_after` in seconds. It replaces the wait from
the table when it is longer, but no wait is ever longer than 10 seconds.
