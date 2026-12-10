// Package cache implements a fixed-capacity key-value store with LRU eviction.
package cache

import "container/list"

type entry struct {
	key   string
	value int
}

// Cache stores int values by string key, evicting the least-recently-used
// entry once it reaches capacity.
type Cache struct {
	capacity int
	items    map[string]*list.Element
	order    *list.List
}

// New returns a cache that holds at most capacity entries.
func New(capacity int) *Cache {
	return &Cache{
		capacity: capacity,
		items:    make(map[string]*list.Element),
		order:    list.New(),
	}
}

// Get returns the value for key, and whether it was present. A hit marks the
// key as most-recently used.
func (c *Cache) Get(key string) (int, bool) {
	el, ok := c.items[key]
	if !ok {
		return 0, false
	}
	c.order.MoveToFront(el)
	return el.Value.(*entry).value, true
}

// Set stores value under key, evicting the least-recently-used entry if the
// cache is full.
func (c *Cache) Set(key string, value int) {
	if el, ok := c.items[key]; ok {
		el.Value.(*entry).value = value
		c.order.MoveToFront(el)
		return
	}
	if c.capacity <= 0 {
		return
	}
	el := c.order.PushFront(&entry{key: key, value: value})
	c.items[key] = el
	if c.order.Len() > c.capacity {
		oldest := c.order.Back()
		c.order.Remove(oldest)
		delete(c.items, oldest.Value.(*entry).key)
	}
}

// Len returns the number of entries currently stored.
func (c *Cache) Len() int {
	return len(c.items)
}

// Cap returns the maximum number of entries the cache will hold.
func (c *Cache) Cap() int {
	return c.capacity
}
