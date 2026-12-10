// Package retry runs a function repeatedly until it succeeds.
package retry

import "time"

// Retry calls fn up to attempts times, waiting backoff between failures, until
// fn returns nil. It returns the last error if all attempts fail.
func Retry(attempts int, backoff time.Duration, fn func() error) error {
	var last error
	for i := 0; i < attempts; i++ {
		last = fn()
		if last == nil {
			return nil
		}
		if i < attempts-1 {
			time.Sleep(backoff)
		}
	}
	return last
}
