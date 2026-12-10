// Package migrate runs ordered schema migrations and records their progress.
package migrate

import "fmt"

// Migration is one versioned step. Its statements run in order.
type Migration struct {
	Version    int
	Name       string
	Statements []string
}

// MigrationError reports which migration failed.
type MigrationError struct {
	Version int
	Name    string
	Err     error
}

func (e *MigrationError) Error() string {
	return fmt.Sprintf("migration %d (%s): %v", e.Version, e.Name, e.Err)
}

// Unwrap exposes the underlying database error.
func (e *MigrationError) Unwrap() error { return e.Err }
