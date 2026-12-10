package migrate_test

import (
	"errors"
	"path/filepath"
	"slices"
	"testing"

	"example.com/migrate"
)

func hiddenMigrations() []migrate.Migration {
	return []migrate.Migration{
		{Version: 1, Name: "users", Statements: []string{"create table users"}},
		{Version: 2, Name: "posts", Statements: []string{"create table posts"}},
		{Version: 3, Name: "indexes", Statements: []string{"create index posts_user", "create index posts_created"}},
		{Version: 4, Name: "comments", Statements: []string{"create table comments"}},
	}
}

func hiddenRunner(t *testing.T, db *migrate.MemDB) (*migrate.Runner, *migrate.FileStore) {
	t.Helper()
	store := migrate.NewFileStore(filepath.Join(t.TempDir(), "state.json"))
	return migrate.NewRunner(db, store), store
}

func hiddenState(t *testing.T, store *migrate.FileStore) migrate.State {
	t.Helper()
	state, err := store.Load()
	if err != nil {
		t.Fatalf("Load: %v", err)
	}
	return state
}

func hiddenVersions(got []int, want ...int) bool {
	return slices.Equal(got, want)
}

func hiddenCount(statements []string, statement string) int {
	count := 0
	for _, executed := range statements {
		if executed == statement {
			count++
		}
	}
	return count
}

func TestHiddenMigrationsRunInNumericOrder(t *testing.T) {
	db := migrate.NewMemDB()
	store := migrate.NewFileStore(filepath.Join(t.TempDir(), "state.json"))
	runner := migrate.NewRunner(db, store)
	unsorted := []migrate.Migration{
		{Version: 10, Name: "ten", Statements: []string{"ten"}},
		{Version: 2, Name: "two", Statements: []string{"two"}},
		{Version: 1, Name: "one", Statements: []string{"one"}},
		{Version: 9, Name: "nine", Statements: []string{"nine"}},
	}
	if err := runner.Migrate(unsorted); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	want := []string{"one", "two", "nine", "ten"}
	if got := db.Executed(); !slices.Equal(got, want) {
		t.Fatalf("executed %v, want %v", got, want)
	}
	if state := hiddenState(t, store); !hiddenVersions(state.Applied, 1, 2, 9, 10) {
		t.Fatalf("applied = %v, want [1 2 9 10]", state.Applied)
	}
}

func TestHiddenFailureRecordsExactlyTheAppliedPrefix(t *testing.T) {
	db := migrate.NewMemDB()
	db.FailOn("create index posts_created", errors.New("index exists"))
	runner, store := hiddenRunner(t, db)

	err := runner.Migrate(hiddenMigrations())
	if err == nil {
		t.Fatal("Migrate should report the failure")
	}
	var migrationErr *migrate.MigrationError
	if !errors.As(err, &migrationErr) || migrationErr.Version != 3 {
		t.Fatalf("error = %v, want a MigrationError for version 3", err)
	}

	state := hiddenState(t, store)
	if !hiddenVersions(state.Applied, 1, 2) {
		t.Fatalf("applied = %v, want exactly the completed prefix [1 2]", state.Applied)
	}
	if state.Failed == nil || state.Failed.Version != 3 {
		t.Fatalf("failed = %+v, want version 3", state.Failed)
	}

	want := []string{"create table users", "create table posts", "create index posts_user"}
	if got := db.Executed(); !slices.Equal(got, want) {
		t.Fatalf("executed %v, want %v", got, want)
	}
}

func TestHiddenRerunSkipsAppliedAndRetriesTheFailure(t *testing.T) {
	db := migrate.NewMemDB()
	db.FailOn("create index posts_created", errors.New("index exists"))
	runner, store := hiddenRunner(t, db)
	if err := runner.Migrate(hiddenMigrations()); err == nil {
		t.Fatal("first run should fail")
	}

	if err := runner.Migrate(hiddenMigrations()); err == nil {
		t.Fatal("second run should still fail")
	}
	executed := db.Executed()
	if got := hiddenCount(executed, "create table users"); got != 1 {
		t.Fatalf("version 1 ran %d times, want 1", got)
	}
	if got := hiddenCount(executed, "create table posts"); got != 1 {
		t.Fatalf("version 2 ran %d times, want 1", got)
	}
	if got := hiddenCount(executed, "create index posts_user"); got != 2 {
		t.Fatalf("the failed migration ran %d times, want 2 attempts", got)
	}
	if got := hiddenCount(executed, "create table comments"); got != 0 {
		t.Fatalf("version 4 ran %d times, want 0", got)
	}

	state := hiddenState(t, store)
	if !hiddenVersions(state.Applied, 1, 2) {
		t.Fatalf("applied = %v, want [1 2]", state.Applied)
	}
	if state.Failed == nil || state.Failed.Version != 3 {
		t.Fatalf("failed = %+v, want version 3", state.Failed)
	}
}

func TestHiddenRerunResumesAfterTheFailureIsFixed(t *testing.T) {
	db := migrate.NewMemDB()
	db.FailOn("create index posts_created", errors.New("index exists"))
	runner, store := hiddenRunner(t, db)
	if err := runner.Migrate(hiddenMigrations()); err == nil {
		t.Fatal("first run should fail")
	}

	db.ClearFailure("create index posts_created")
	if err := runner.Migrate(hiddenMigrations()); err != nil {
		t.Fatalf("rerun: %v", err)
	}

	state := hiddenState(t, store)
	if !hiddenVersions(state.Applied, 1, 2, 3, 4) {
		t.Fatalf("applied = %v, want [1 2 3 4]", state.Applied)
	}
	if state.Failed != nil {
		t.Fatalf("failed = %+v, want it cleared after the recovery", state.Failed)
	}
	executed := db.Executed()
	for _, statement := range []string{"create table users", "create table posts", "create table comments"} {
		if got := hiddenCount(executed, statement); got != 1 {
			t.Fatalf("%q ran %d times, want 1: the applied migrations must not be replayed", statement, got)
		}
	}
	if got := hiddenCount(executed, "create index posts_created"); got != 1 {
		t.Fatalf("the retried migration's last statement ran %d times, want 1", got)
	}
	if got := hiddenCount(executed, "create index posts_user"); got != 2 {
		t.Fatalf("the retried migration's first statement ran %d times, want 2", got)
	}
}

func TestHiddenFinishedPlanRerunsNothing(t *testing.T) {
	db := migrate.NewMemDB()
	runner, store := hiddenRunner(t, db)
	if err := runner.Migrate(hiddenMigrations()); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	before := len(db.Executed())
	if err := runner.Migrate(hiddenMigrations()); err != nil {
		t.Fatalf("rerun: %v", err)
	}
	if after := len(db.Executed()); after != before {
		t.Fatalf("rerun executed %d extra statements", after-before)
	}
	state := hiddenState(t, store)
	if !hiddenVersions(state.Applied, 1, 2, 3, 4) {
		t.Fatalf("applied = %v, want [1 2 3 4]", state.Applied)
	}
}

func TestHiddenStateOutlivesTheStoreInstance(t *testing.T) {
	path := filepath.Join(t.TempDir(), "state.json")
	db := migrate.NewMemDB()
	if err := migrate.NewRunner(db, migrate.NewFileStore(path)).Migrate(hiddenMigrations()); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	state, err := migrate.NewFileStore(path).Load()
	if err != nil {
		t.Fatalf("Load: %v", err)
	}
	if !hiddenVersions(state.Applied, 1, 2, 3, 4) || state.Failed != nil {
		t.Fatalf("reloaded state = %+v", state)
	}
}

func TestHiddenBrokenPlansAreStillRejected(t *testing.T) {
	planner := migrate.Planner{}
	_, err := planner.Plan([]migrate.Migration{
		{Version: 10, Name: "ten"},
		{Version: 10, Name: "ten again"},
	})
	if !errors.Is(err, migrate.ErrDuplicateVersion) {
		t.Fatalf("duplicate error = %v", err)
	}
	_, err = planner.Plan([]migrate.Migration{{Version: 0, Name: "zero"}})
	if !errors.Is(err, migrate.ErrInvalidVersion) {
		t.Fatalf("invalid version error = %v", err)
	}
}
