// Package scheduler decides when a task becomes due.
package scheduler

import "time"

// Task is a unit of work with an optional name and a due time.
type Task struct {
	Name string
	Due  time.Time
}

// IsDue reports whether task is due now (now is on or after task.Due).
func IsDue(task Task) bool {
	return !time.Now().Before(task.Due)
}
