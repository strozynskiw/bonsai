export interface CacheStats {
  hits: number;
  misses: number;
}

/**
 * A tiny memoisation map: values are computed on first use and kept under
 * their key until that key is invalidated.
 */
export class KeyedCache<V> {
  private readonly entries: Map<string, V> = new Map();
  private hits = 0;
  private misses = 0;

  get(key: string, compute: () => V): V {
    if (this.entries.has(key)) {
      this.hits += 1;
      return this.entries.get(key) as V;
    }
    this.misses += 1;
    const value = compute();
    this.entries.set(key, value);
    return value;
  }

  has(key: string): boolean {
    return this.entries.has(key);
  }

  invalidate(key: string): boolean {
    return this.entries.delete(key);
  }

  clear(): void {
    this.entries.clear();
  }

  get size(): number {
    return this.entries.size;
  }

  stats(): CacheStats {
    return { hits: this.hits, misses: this.misses };
  }

  resetStats(): void {
    this.hits = 0;
    this.misses = 0;
  }
}
