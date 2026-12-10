// Package scheduler decides when a task becomes due.
package scheduler

import "time"

// Task is a unit of work with an optional name and a due time.
type Task struct {
	Name string
	Due  time.Time
}

// IsDue reports whether task is due at the clock's current time (on or after
// task.Due).
func IsDue(clock Clock, task Task) bool {
	return !clock.Now().Before(task.Due)
}
