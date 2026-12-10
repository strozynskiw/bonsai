package ratelimit

import (
	"math"
	"time"
)

// bucket is the token state of a single key.
type bucket struct {
	tokens float64
	last   time.Time
}

// newBucket starts a bucket with a full burst.
func newBucket(now time.Time, burst int) *bucket {
	return &bucket{tokens: float64(burst), last: now}
}

// refill tops the bucket up, at rate tokens per second, to at most burst.
// A clock that moved backwards earns nothing.
func (b *bucket) refill(now time.Time, rate float64, burst int) {
	if !now.After(b.last) {
		return
	}
	elapsed := now.Sub(b.last).Seconds()
	b.tokens = math.Min(float64(burst), b.tokens+elapsed*rate)
	b.last = now
}

// take spends one token when the bucket has one.
func (b *bucket) take(now time.Time, rate float64, burst int) bool {
	b.refill(now, rate, burst)
	if b.tokens < 1 {
		return false
	}
	b.tokens -= 1
	return true
}

// retryAfter reports how long until one token is available again.
func (b *bucket) retryAfter(rate float64) time.Duration {
	if b.tokens >= 1 {
		return 0
	}
	missing := 1 - b.tokens
	return time.Duration(missing / rate * float64(time.Second))
}
