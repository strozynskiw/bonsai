package scheduler

import (
	"testing"
	"time"
)

func TestIsDuePastAndFuture(t *testing.T) {
	if !IsDue(Task{Name: "past", Due: time.Now().Add(-time.Hour)}) {
		t.Fatal("past task should be due")
	}
	if IsDue(Task{Name: "future", Due: time.Now().Add(time.Hour)}) {
		t.Fatal("future task should not be due")
	}
}
