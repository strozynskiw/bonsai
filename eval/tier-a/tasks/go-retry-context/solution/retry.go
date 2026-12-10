// Package retry runs a function repeatedly until it succeeds.
package retry

import (
	"context"
	"time"
)

// Retry calls fn up to attempts times, waiting backoff between failures, until
// fn returns nil. It returns the last error if all attempts fail.
func Retry(attempts int, backoff time.Duration, fn func() error) error {
	return RetryContext(context.Background(), attempts, backoff, fn)
}

// RetryContext behaves like Retry but stops as soon as ctx is done, returning
// ctx.Err().
func RetryContext(ctx context.Context, attempts int, backoff time.Duration, fn func() error) error {
	var last error
	for i := 0; i < attempts; i++ {
		if err := ctx.Err(); err != nil {
			return err
		}
		last = fn()
		if last == nil {
			return nil
		}
		if i < attempts-1 {
			select {
			case <-ctx.Done():
				return ctx.Err()
			case <-time.After(backoff):
			}
		}
	}
	return last
}
