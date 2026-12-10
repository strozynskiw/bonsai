package migrate

// Runner plans and executes the migrations it has not applied yet.
type Runner struct {
	planner  Planner
	executor *Executor
	store    *FileStore
}

// NewRunner returns a runner using db and store.
func NewRunner(db Database, store *FileStore) *Runner {
	return &Runner{executor: NewExecutor(db, store), store: store}
}

// Migrate brings the database up to date with migrations.
func (r *Runner) Migrate(migrations []Migration) error {
	plan, err := r.planner.Plan(migrations)
	if err != nil {
		return err
	}

	state, err := r.store.Load()
	if err != nil {
		return err
	}

	pending := make([]Migration, 0, len(plan))
	for _, migration := range plan {
		if !state.isApplied(migration.Version) {
			pending = append(pending, migration)
		}
	}
	if len(pending) == 0 {
		return nil
	}

	// The executor owns the state file: it saves after every step, including
	// the failing one, so the runner never writes a stale snapshot.
	return r.executor.Run(pending)
}
