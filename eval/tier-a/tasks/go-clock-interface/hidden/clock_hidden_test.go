package scheduler

import (
	"testing"
	"time"
)

type fakeClock struct {
	now time.Time
}

func (f fakeClock) Now() time.Time { return f.now }

// dueAt exercises IsDue through the Clock interface.
func dueAt(clock Clock, due time.Time) bool {
	return IsDue(clock, Task{Due: due})
}

func TestIsDueUsesProvidedClock(t *testing.T) {
	base := time.Date(2024, 3, 4, 12, 0, 0, 0, time.UTC)
	clock := fakeClock{now: base}

	// Exactly at the due time: due.
	if !dueAt(clock, base) {
		t.Fatal("task due exactly now should be due")
	}
	// Due in the future: not due.
	if dueAt(clock, base.Add(time.Second)) {
		t.Fatal("future task should not be due")
	}
	// Due in the past: due.
	if !dueAt(clock, base.Add(-time.Second)) {
		t.Fatal("past task should be due")
	}
}
