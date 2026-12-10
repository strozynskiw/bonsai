import type { KeyedCache } from './cache.ts';
import type { User, UserStore } from './store.ts';

/**
 * Cached read paths over the store. Each accessor owns one key shape, so the
 * same user can be cached under its id, its email and the list.
 */
export class UserLoader {
  private readonly store: UserStore;
  private readonly cache: KeyedCache<unknown>;

  constructor(store: UserStore, cache: KeyedCache<unknown>) {
    this.store = store;
    this.cache = cache;
  }

  getUser(id: string): User | undefined {
    return this.cache.get(`user:${id}`, () => this.store.find(id)) as User | undefined;
  }

  getUserByEmail(email: string): User | undefined {
    return this.cache.get(`email:${email}`, () => this.store.findByEmail(email)) as
      | User
      | undefined;
  }

  listUsers(): User[] {
    return this.cache.get('users:all', () => this.store.all()) as User[];
  }

  forgetUser(id: string): void {
    this.cache.invalidate(`user:${id}`);
  }

  forgetEmail(email: string): void {
    this.cache.invalidate(`email:${email}`);
  }

  forgetList(): void {
    this.cache.invalidate('users:all');
  }
}
