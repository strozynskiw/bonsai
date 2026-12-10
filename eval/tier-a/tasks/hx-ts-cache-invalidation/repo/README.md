# user-directory

Cached user reads over a small in-memory store.

- `src/store.ts` — `UserStore`, the source of truth (sorted list, email index).
- `src/cache.ts` — `KeyedCache`, the memoisation map and its hit/miss counters.
- `src/loader.ts` — `UserLoader`, one cache key shape per accessor.
- `src/api.ts` — `UserDirectory`, the read/write API used by the HTTP layer.
- `src/index.ts` — the public exports.

Run the tests with:

```sh
node --test
```
