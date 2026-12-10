package scheduler

import (
	"testing"
	"time"
)

func TestIsDuePastAndFuture(t *testing.T) {
	now := time.Now()
	if !IsDue(SystemClock{}, Task{Name: "past", Due: now.Add(-time.Hour)}) {
		t.Fatal("past task should be due")
	}
	if IsDue(SystemClock{}, Task{Name: "future", Due: now.Add(time.Hour)}) {
		t.Fatal("future task should not be due")
	}
}
