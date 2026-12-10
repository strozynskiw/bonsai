package ratelimit_test

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"example.com/ratelimit"
)

func testClock() *ratelimit.FakeClock {
	return ratelimit.NewFakeClock(time.Unix(1_700_000_000, 0))
}

func newLimiter(t *testing.T, cfg ratelimit.Config) (*ratelimit.Limiter, *ratelimit.FakeClock) {
	t.Helper()
	clock := testClock()
	limiter, err := ratelimit.NewLimiter(cfg, clock)
	if err != nil {
		t.Fatalf("NewLimiter: %v", err)
	}
	return limiter, clock
}

func TestConfigValidation(t *testing.T) {
	clock := testClock()
	cases := []struct {
		cfg  ratelimit.Config
		want error
	}{
		{ratelimit.Config{Rate: 0, Burst: 1, IdleTTL: time.Minute}, ratelimit.ErrInvalidRate},
		{ratelimit.Config{Rate: 1, Burst: 0, IdleTTL: time.Minute}, ratelimit.ErrInvalidBurst},
		{ratelimit.Config{Rate: 1, Burst: 1, IdleTTL: 0}, ratelimit.ErrInvalidTTL},
	}
	for _, tc := range cases {
		if _, err := ratelimit.NewLimiter(tc.cfg, clock); !errors.Is(err, tc.want) {
			t.Fatalf("NewLimiter(%+v) error = %v, want %v", tc.cfg, err, tc.want)
		}
	}
	if _, err := ratelimit.NewLimiter(ratelimit.Config{Rate: 1, Burst: 1, IdleTTL: time.Second}, nil); !errors.Is(err, ratelimit.ErrNilClock) {
		t.Fatalf("nil clock error = %v", err)
	}
}

func TestBurstIsEnforced(t *testing.T) {
	limiter, _ := newLimiter(t, ratelimit.Config{Rate: 1, Burst: 2, IdleTTL: time.Minute})
	if !limiter.Allow("a") || !limiter.Allow("a") {
		t.Fatal("the first burst requests should pass")
	}
	if limiter.Allow("a") {
		t.Fatal("requests beyond the burst should be denied")
	}
}

func TestKeysAreIndependent(t *testing.T) {
	limiter, _ := newLimiter(t, ratelimit.Config{Rate: 1, Burst: 1, IdleTTL: time.Minute})
	if !limiter.Allow("a") {
		t.Fatal("first key should pass")
	}
	if !limiter.Allow("b") {
		t.Fatal("second key should have its own bucket")
	}
	if limiter.Allow("a") {
		t.Fatal("first key is exhausted")
	}
	if limiter.Len() != 2 {
		t.Fatalf("Len() = %d, want 2", limiter.Len())
	}
}

func TestMiddlewareRejectsWithRetryAfter(t *testing.T) {
	limiter, _ := newLimiter(t, ratelimit.Config{Rate: 1, Burst: 1, IdleTTL: time.Minute})
	handler := limiter.Middleware(ratelimit.ByHeader("X-Key"))(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusNoContent)
	}))

	first := httptest.NewRecorder()
	request := httptest.NewRequest(http.MethodGet, "/", nil)
	request.Header.Set("X-Key", "client-1")
	handler.ServeHTTP(first, request)
	if first.Code != http.StatusNoContent {
		t.Fatalf("first request status = %d", first.Code)
	}

	second := httptest.NewRecorder()
	handler.ServeHTTP(second, request)
	if second.Code != http.StatusTooManyRequests {
		t.Fatalf("second request status = %d", second.Code)
	}
	if got := second.Header().Get("Retry-After"); got != "1" {
		t.Fatalf("Retry-After = %q, want \"1\"", got)
	}
}

func TestFakeClockMoves(t *testing.T) {
	clock := testClock()
	start := clock.Now()
	clock.Advance(1500 * time.Millisecond)
	if got := clock.Now().Sub(start); got != 1500*time.Millisecond {
		t.Fatalf("advanced by %v", got)
	}
}
