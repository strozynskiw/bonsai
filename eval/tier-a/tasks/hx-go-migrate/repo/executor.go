package migrate

import "fmt"

// Executor runs migrations and keeps the store in step with them.
type Executor struct {
	db    Database
	store *FileStore
}

// NewExecutor returns an executor writing progress to store.
func NewExecutor(db Database, store *FileStore) *Executor {
	return &Executor{db: db, store: store}
}

// Run applies every migration in plan.
func (e *Executor) Run(plan []Migration) error {
	state, err := e.store.Load()
	if err != nil {
		return err
	}

	for _, migration := range plan {
		state.markApplied(migration.Version)
		for _, statement := range migration.Statements {
			if err := e.db.Exec(statement); err != nil {
				return &MigrationError{Version: migration.Version, Name: migration.Name, Err: err}
			}
		}
	}

	if err := e.store.Save(state); err != nil {
		return fmt.Errorf("migrate: saving state: %w", err)
	}
	return nil
}
