import { KeyedCache } from './cache.ts';
import type { CacheStats } from './cache.ts';
import { UserLoader } from './loader.ts';
import { UserStore } from './store.ts';
import type { User } from './store.ts';

export interface NewUser {
  id: string;
  name: string;
  email: string;
  team: string;
}

/** The public read/write API in front of the store and its cache. */
export class UserDirectory {
  private readonly store: UserStore;
  private readonly cache: KeyedCache<unknown>;
  private readonly loader: UserLoader;

  constructor() {
    this.store = new UserStore();
    this.cache = new KeyedCache<unknown>();
    this.loader = new UserLoader(this.store, this.cache);
  }

  get(id: string): User | undefined {
    return this.loader.getUser(id);
  }

  findByEmail(email: string): User | undefined {
    return this.loader.getUserByEmail(email);
  }

  list(): User[] {
    return this.loader.listUsers();
  }

  create(user: NewUser): User {
    const created = this.store.insert(user);
    this.loader.forgetList();
    this.loader.forgetUser(created.id);
    this.loader.forgetEmail(created.email);
    return created;
  }

  update(id: string, changes: Partial<Omit<User, 'id'>>): User {
    const before = this.store.find(id);
    const updated = this.store.update(id, changes);
    this.loader.forgetUser(id);
    this.loader.forgetList();
    if (before !== undefined) {
      this.loader.forgetEmail(before.email);
    }
    this.loader.forgetEmail(updated.email);
    return updated;
  }

  delete(id: string): boolean {
    const before = this.store.find(id);
    const removed = this.store.remove(id);
    this.loader.forgetUser(id);
    this.loader.forgetList();
    if (before !== undefined) {
      this.loader.forgetEmail(before.email);
    }
    return removed;
  }

  stats(): CacheStats {
    return this.cache.stats();
  }

  resetStats(): void {
    this.cache.resetStats();
  }

  cacheSize(): number {
    return this.cache.size;
  }
}
