package ratelimit_test

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"example.com/ratelimit"
)

func hiddenClock() *ratelimit.FakeClock {
	return ratelimit.NewFakeClock(time.Unix(1_700_000_000, 0))
}

func hiddenConfig(rate float64, burst int, ttl time.Duration) ratelimit.Config {
	return ratelimit.Config{Rate: rate, Burst: burst, IdleTTL: ttl}
}

func hiddenLimiter(t *testing.T, cfg ratelimit.Config, clock *ratelimit.FakeClock) *ratelimit.Limiter {
	t.Helper()
	limiter, err := ratelimit.NewLimiter(cfg, clock)
	if err != nil {
		t.Fatalf("NewLimiter(%+v): %v", cfg, err)
	}
	return limiter
}

func hiddenWantDuration(t *testing.T, got, want time.Duration) {
	t.Helper()
	diff := got - want
	if diff < 0 {
		diff = -diff
	}
	if diff > 5*time.Millisecond {
		t.Fatalf("RetryAfter = %v, want about %v", got, want)
	}
}

func TestHiddenRefillIsContinuous(t *testing.T) {
	clock := hiddenClock()
	limiter := hiddenLimiter(t, hiddenConfig(2, 2, time.Minute), clock)
	if !limiter.Allow("k") || !limiter.Allow("k") {
		t.Fatal("the initial burst should pass")
	}
	if limiter.Allow("k") {
		t.Fatal("an empty bucket must deny")
	}

	clock.Advance(500 * time.Millisecond)
	if !limiter.Allow("k") {
		t.Fatal("half a second at 2 tokens per second should refill one token")
	}
	if limiter.Allow("k") {
		t.Fatal("only one token should have been refilled")
	}

	clock.Advance(250 * time.Millisecond)
	if limiter.Allow("k") {
		t.Fatal("a quarter second is not enough for a token at 2 per second")
	}
	clock.Advance(250 * time.Millisecond)
	if !limiter.Allow("k") {
		t.Fatal("the second quarter second completes the token")
	}
}

func TestHiddenRefillIsCappedAtBurst(t *testing.T) {
	clock := hiddenClock()
	limiter := hiddenLimiter(t, hiddenConfig(1, 2, time.Minute), clock)
	if !limiter.Allow("k") || !limiter.Allow("k") {
		t.Fatal("the initial burst should pass")
	}
	clock.Advance(10 * time.Second)
	if !limiter.Allow("k") || !limiter.Allow("k") {
		t.Fatal("a long idle period should restore the whole burst")
	}
	if limiter.Allow("k") {
		t.Fatal("the bucket must not grow past the burst")
	}
}

func TestHiddenRetryAfterTracksTheRefill(t *testing.T) {
	clock := hiddenClock()
	limiter := hiddenLimiter(t, hiddenConfig(2, 1, time.Minute), clock)
	if got := limiter.RetryAfter("fresh"); got != 0 {
		t.Fatalf("RetryAfter for an unknown key = %v, want 0", got)
	}

	if !limiter.Allow("k") || limiter.Allow("k") {
		t.Fatal("burst of one allows exactly one request")
	}
	hiddenWantDuration(t, limiter.RetryAfter("k"), 500*time.Millisecond)

	clock.Advance(250 * time.Millisecond)
	hiddenWantDuration(t, limiter.RetryAfter("k"), 250*time.Millisecond)
	if limiter.Allow("k") {
		t.Fatal("half a token is not enough")
	}
	clock.Advance(250 * time.Millisecond)
	if !limiter.Allow("k") {
		t.Fatal("the key should pass after a full token refilled")
	}
}

func TestHiddenIdleKeysAreEvictedAndStartFullAgain(t *testing.T) {
	clock := hiddenClock()
	limiter := hiddenLimiter(t, hiddenConfig(1, 2, time.Second), clock)
	if !limiter.Allow("a") || !limiter.Allow("a") {
		t.Fatal("burst of two should pass twice")
	}

	clock.Advance(500 * time.Millisecond)
	if !limiter.Allow("b") {
		t.Fatal("b should pass")
	}
	if limiter.Len() != 2 {
		t.Fatalf("Len() = %d, want 2 while both keys are fresh", limiter.Len())
	}

	clock.Advance(700 * time.Millisecond) // a has now been idle for 1.2s > ttl
	if !limiter.Allow("b") {
		t.Fatal("b should pass again")
	}
	if limiter.Len() != 1 {
		t.Fatalf("Len() = %d after eviction, want 1", limiter.Len())
	}

	if !limiter.Allow("a") || !limiter.Allow("a") {
		t.Fatal("a key that comes back after eviction should start with a full burst")
	}
	if limiter.Allow("a") {
		t.Fatal("the burst is still two")
	}
	if limiter.Len() != 2 {
		t.Fatalf("Len() = %d, want 2 after a returns", limiter.Len())
	}
}

func TestHiddenBackwardsClockAddsNoTokens(t *testing.T) {
	clock := hiddenClock()
	limiter := hiddenLimiter(t, hiddenConfig(1, 2, time.Minute), clock)
	if !limiter.Allow("k") || !limiter.Allow("k") {
		t.Fatal("the initial burst should pass")
	}
	clock.Advance(-time.Minute)
	if limiter.Allow("k") {
		t.Fatal("a clock that jumped backwards must not refill tokens")
	}
	clock.Advance(time.Minute) // back to the instant of the first two requests
	if limiter.Allow("k") {
		t.Fatal("the backwards jump must not have credited tokens")
	}
}

func TestHiddenConcurrentAllowsRespectTheBurst(t *testing.T) {
	limiter := hiddenLimiter(t, hiddenConfig(0.0001, 5, time.Minute), hiddenClock())
	var allowed int32
	var wg sync.WaitGroup
	for i := 0; i < 64; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if limiter.Allow("shared") {
				atomic.AddInt32(&allowed, 1)
			}
		}()
	}
	wg.Wait()
	if allowed != 5 {
		t.Fatalf("allowed = %d concurrent requests, want 5", allowed)
	}
	if limiter.Len() != 1 {
		t.Fatalf("Len() = %d, want 1", limiter.Len())
	}
}

func TestHiddenMiddlewareUsesRetryAfter(t *testing.T) {
	limiter := hiddenLimiter(t, hiddenConfig(0.5, 1, time.Minute), hiddenClock())
	handler := limiter.Middleware(ratelimit.ByHeader("X-Key"))(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusNoContent)
	}))

	request := httptest.NewRequest(http.MethodGet, "/", nil)
	request.Header.Set("X-Key", "client-1")
	first := httptest.NewRecorder()
	handler.ServeHTTP(first, request)
	if first.Code != http.StatusNoContent {
		t.Fatalf("first request status = %d, want 204", first.Code)
	}

	second := httptest.NewRecorder()
	handler.ServeHTTP(second, request)
	if second.Code != http.StatusTooManyRequests {
		t.Fatalf("second request status = %d, want 429", second.Code)
	}
	if got := second.Header().Get("Retry-After"); got != "2" {
		t.Fatalf("Retry-After = %q, want \"2\" for a 2 second refill", got)
	}

	other := httptest.NewRequest(http.MethodGet, "/", nil)
	other.Header.Set("X-Key", "client-2")
	third := httptest.NewRecorder()
	handler.ServeHTTP(third, other)
	if third.Code != http.StatusNoContent {
		t.Fatalf("a different key should not be limited, status = %d", third.Code)
	}
}

func TestHiddenConfigErrorsAreStillReported(t *testing.T) {
	clock := hiddenClock()
	if _, err := ratelimit.NewLimiter(hiddenConfig(0, 1, time.Minute), clock); !errors.Is(err, ratelimit.ErrInvalidRate) {
		t.Fatalf("rate error = %v", err)
	}
	if _, err := ratelimit.NewLimiter(hiddenConfig(1, 0, time.Minute), clock); !errors.Is(err, ratelimit.ErrInvalidBurst) {
		t.Fatalf("burst error = %v", err)
	}
	if _, err := ratelimit.NewLimiter(hiddenConfig(1, 1, 0), clock); !errors.Is(err, ratelimit.ErrInvalidTTL) {
		t.Fatalf("ttl error = %v", err)
	}
}
