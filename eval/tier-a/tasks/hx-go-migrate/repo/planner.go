package migrate

import (
	"errors"
	"fmt"
	"sort"
)

// Plan errors.
var (
	ErrDuplicateVersion = errors.New("migrate: duplicate migration version")
	ErrInvalidVersion   = errors.New("migrate: migration versions must be positive")
)

// Planner orders migrations and rejects broken plans.
type Planner struct{}

// Plan returns the migrations in ascending version order.
func (p Planner) Plan(migrations []Migration) ([]Migration, error) {
	ordered := make([]Migration, len(migrations))
	copy(ordered, migrations)
	sort.SliceStable(ordered, func(i, j int) bool {
		return fmt.Sprint(ordered[i].Version) < fmt.Sprint(ordered[j].Version)
	})

	seen := make(map[int]bool, len(ordered))
	for _, migration := range ordered {
		if migration.Version <= 0 {
			return nil, fmt.Errorf("%w: %d", ErrInvalidVersion, migration.Version)
		}
		if seen[migration.Version] {
			return nil, fmt.Errorf("%w: %d", ErrDuplicateVersion, migration.Version)
		}
		seen[migration.Version] = true
	}
	return ordered, nil
}
