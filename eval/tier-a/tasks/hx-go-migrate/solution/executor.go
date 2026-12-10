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
//
// Each migration is recorded the moment it succeeds, so a failure further down
// the plan leaves exactly the completed prefix on disk. A failure is recorded
// against its own version and never counts as applied.
func (e *Executor) Run(plan []Migration) error {
	state, err := e.store.Load()
	if err != nil {
		return err
	}

	for _, migration := range plan {
		if err := e.apply(migration); err != nil {
			state.Failed = &Failure{Version: migration.Version, Err: err.Error()}
			if saveErr := e.store.Save(state); saveErr != nil {
				return fmt.Errorf("migrate: saving state: %w", saveErr)
			}
			return &MigrationError{Version: migration.Version, Name: migration.Name, Err: err}
		}
		state.markApplied(migration.Version)
		state.clearFailed(migration.Version)
		if err := e.store.Save(state); err != nil {
			return fmt.Errorf("migrate: saving state: %w", err)
		}
	}
	return nil
}

func (e *Executor) apply(migration Migration) error {
	for _, statement := range migration.Statements {
		if err := e.db.Exec(statement); err != nil {
			return err
		}
	}
	return nil
}
