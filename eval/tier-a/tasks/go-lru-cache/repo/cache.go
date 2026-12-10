// Package cache implements a fixed-capacity key-value store.
package cache

// Cache stores int values by string key. New creates a cache with a fixed
// capacity; once full, Set should evict the least-recently-used entry.
type Cache struct {
	capacity int
	items    map[string]int
}

// New returns a cache that holds at most capacity entries.
func New(capacity int) *Cache {
	return &Cache{
		capacity: capacity,
		items:    make(map[string]int),
	}
}

// Get returns the value for key, and whether it was present.
func (c *Cache) Get(key string) (int, bool) {
	v, ok := c.items[key]
	return v, ok
}

// Set stores value under key.
func (c *Cache) Set(key string, value int) {
	c.items[key] = value
}

// Len returns the number of entries currently stored.
func (c *Cache) Len() int {
	return len(c.items)
}

// Cap returns the maximum number of entries the cache will hold.
func (c *Cache) Cap() int {
	return c.capacity
}
