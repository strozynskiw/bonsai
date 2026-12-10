// Package ratelimit provides a per-key HTTP rate limiter.
package ratelimit

import (
	"errors"
	"sync"
	"time"
)

// Config configures a Limiter.
type Config struct {
	// Rate is how many tokens are added per second.
	Rate float64
	// Burst is the capacity of every key's bucket.
	Burst int
	// IdleTTL is how long a key may go untouched before it is forgotten.
	IdleTTL time.Duration
}

// Configuration errors returned by NewLimiter.
var (
	ErrInvalidRate  = errors.New("ratelimit: rate must be positive")
	ErrInvalidBurst = errors.New("ratelimit: burst must be positive")
	ErrInvalidTTL   = errors.New("ratelimit: idle ttl must be positive")
	ErrNilClock     = errors.New("ratelimit: clock must not be nil")
)

func (c Config) validate() error {
	if c.Rate <= 0 {
		return ErrInvalidRate
	}
	if c.Burst <= 0 {
		return ErrInvalidBurst
	}
	if c.IdleTTL <= 0 {
		return ErrInvalidTTL
	}
	return nil
}

// Limiter keeps one token bucket per key.
type Limiter struct {
	cfg   Config
	clock Clock

	mu   sync.Mutex
	keys map[string]*bucket
}

// NewLimiter builds a limiter that reads time from clock.
func NewLimiter(cfg Config, clock Clock) (*Limiter, error) {
	if err := cfg.validate(); err != nil {
		return nil, err
	}
	if clock == nil {
		return nil, ErrNilClock
	}
	return &Limiter{cfg: cfg, clock: clock, keys: make(map[string]*bucket)}, nil
}

// Len reports how many keys are currently tracked.
func (l *Limiter) Len() int {
	l.mu.Lock()
	defer l.mu.Unlock()
	return len(l.keys)
}

// Allow reports whether one request for key may proceed.
func (l *Limiter) Allow(key string) bool {
	l.mu.Lock()
	defer l.mu.Unlock()

	now := l.clock.Now()
	l.prune(now)
	b, ok := l.keys[key]
	if !ok {
		b = newBucket(now, l.cfg.Burst)
		l.keys[key] = b
	}
	return b.take(now, l.cfg.Rate, l.cfg.Burst)
}

// RetryAfter reports how long until key could pass again.
func (l *Limiter) RetryAfter(key string) time.Duration {
	l.mu.Lock()
	defer l.mu.Unlock()

	b, ok := l.keys[key]
	if !ok {
		return 0
	}
	snapshot := *b
	snapshot.refill(l.clock.Now(), l.cfg.Rate, l.cfg.Burst)
	return snapshot.retryAfter(l.cfg.Rate)
}

// prune forgets keys that have been idle for longer than IdleTTL.
func (l *Limiter) prune(now time.Time) {
	for key, b := range l.keys {
		if now.Sub(b.last) > l.cfg.IdleTTL {
			delete(l.keys, key)
		}
	}
}
