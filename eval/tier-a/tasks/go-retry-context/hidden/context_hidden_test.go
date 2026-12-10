package retry

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestHiddenRetryContextStopsWhenCancelled(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	calls := 0
	var err error
	done := make(chan struct{})
	go func() {
		err = RetryContext(ctx, 100, time.Hour, func() error {
			calls++
			return errors.New("boom")
		})
		close(done)
	}()

	// Let the first attempt fail and enter the backoff sleep.
	time.Sleep(20 * time.Millisecond)
	cancel()

	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("RetryContext did not stop after cancellation")
	}
	if err != context.Canceled {
		t.Fatalf("err = %v, want context.Canceled", err)
	}
	if calls != 1 {
		t.Fatalf("calls = %d, want 1 (no retry after cancel)", calls)
	}
}

func TestHiddenRetryContextAlreadyCancelled(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	calls := 0
	err := RetryContext(ctx, 5, 0, func() error {
		calls++
		return nil
	})
	if err != context.Canceled {
		t.Fatalf("err = %v, want context.Canceled", err)
	}
	if calls != 0 {
		t.Fatalf("calls = %d, want 0", calls)
	}
}

func TestHiddenRetryContextStillSucceeds(t *testing.T) {
	ctx := context.Background()
	calls := 0
	err := RetryContext(ctx, 4, time.Millisecond, func() error {
		calls++
		if calls < 2 {
			return errors.New("boom")
		}
		return nil
	})
	if err != nil {
		t.Fatalf("err = %v, want nil", err)
	}
	if calls != 2 {
		t.Fatalf("calls = %d, want 2", calls)
	}
}
