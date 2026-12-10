package scheduler

import (
	"testing"
	"time"
)

type hiddenFakeClock struct {
	now time.Time
}

func (f hiddenFakeClock) Now() time.Time { return f.now }

// hiddenDueAt exercises IsDue through the Clock interface.
func hiddenDueAt(clock Clock, due time.Time) bool {
	return IsDue(clock, Task{Due: due})
}

func TestHiddenIsDueUsesProvidedClock(t *testing.T) {
	base := time.Date(2024, 3, 4, 12, 0, 0, 0, time.UTC)
	clock := hiddenFakeClock{now: base}

	// Exactly at the due time: due.
	if !hiddenDueAt(clock, base) {
		t.Fatal("task due exactly now should be due")
	}
	// Due in the future: not due.
	if hiddenDueAt(clock, base.Add(time.Second)) {
		t.Fatal("future task should not be due")
	}
	// Due in the past: due.
	if !hiddenDueAt(clock, base.Add(-time.Second)) {
		t.Fatal("past task should be due")
	}
}
