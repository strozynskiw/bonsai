package ratelimit

import (
	"math"
	"net/http"
	"strconv"
	"time"
)

// KeyFunc derives the limiter key for a request.
type KeyFunc func(*http.Request) string

// ByHeader keys requests by the value of header, falling back to the client
// address when the header is empty.
func ByHeader(header string) KeyFunc {
	return func(r *http.Request) string {
		if value := r.Header.Get(header); value != "" {
			return value
		}
		return ByRemoteAddr(r)
	}
}

// ByRemoteAddr keys requests by the client address.
func ByRemoteAddr(r *http.Request) string { return r.RemoteAddr }

// Middleware rejects denied requests with 429 and a Retry-After header.
func (l *Limiter) Middleware(key KeyFunc) func(http.Handler) http.Handler {
	return func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			k := key(r)
			if !l.Allow(k) {
				w.Header().Set("Retry-After", retryAfterSeconds(l.RetryAfter(k)))
				http.Error(w, "too many requests", http.StatusTooManyRequests)
				return
			}
			next.ServeHTTP(w, r)
		})
	}
}

// retryAfterSeconds renders a wait as whole seconds, rounded up, at least 1.
func retryAfterSeconds(wait time.Duration) string {
	seconds := int(math.Ceil(wait.Seconds()))
	if seconds < 1 {
		seconds = 1
	}
	return strconv.Itoa(seconds)
}
