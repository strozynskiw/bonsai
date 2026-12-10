package migrate_test

import (
	"errors"
	"path/filepath"
	"testing"

	"example.com/migrate"
)

func testMigrations() []migrate.Migration {
	return []migrate.Migration{
		{Version: 1, Name: "create users", Statements: []string{"create table users"}},
		{Version: 2, Name: "create posts", Statements: []string{"create table posts"}},
		{Version: 3, Name: "index posts", Statements: []string{"create index posts_user", "create index posts_created"}},
	}
}

func newRunner(t *testing.T, db *migrate.MemDB) (*migrate.Runner, *migrate.FileStore) {
	t.Helper()
	store := migrate.NewFileStore(filepath.Join(t.TempDir(), "state.json"))
	return migrate.NewRunner(db, store), store
}

func TestSuccessfulRunAppliesEveryMigration(t *testing.T) {
	db := migrate.NewMemDB()
	runner, store := newRunner(t, db)
	if err := runner.Migrate(testMigrations()); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	if got := len(db.Executed()); got != 4 {
		t.Fatalf("executed %d statements, want 4: %v", got, db.Executed())
	}
	state, err := store.Load()
	if err != nil {
		t.Fatalf("Load: %v", err)
	}
	if len(state.Applied) != 3 {
		t.Fatalf("applied = %v, want three versions", state.Applied)
	}
	if state.Failed != nil {
		t.Fatalf("failed = %+v, want nil", state.Failed)
	}
}

func TestRerunOfAFinishedPlanDoesNothing(t *testing.T) {
	db := migrate.NewMemDB()
	runner, _ := newRunner(t, db)
	if err := runner.Migrate(testMigrations()); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	before := len(db.Executed())
	if err := runner.Migrate(testMigrations()); err != nil {
		t.Fatalf("rerun: %v", err)
	}
	if after := len(db.Executed()); after != before {
		t.Fatalf("rerun executed %d more statements", after-before)
	}
}

func TestFailureStopsTheRun(t *testing.T) {
	db := migrate.NewMemDB()
	db.FailOn("create table posts", errors.New("boom"))
	runner, _ := newRunner(t, db)
	if err := runner.Migrate(testMigrations()); err == nil {
		t.Fatal("Migrate should report the failure")
	}
	for _, statement := range db.Executed() {
		if statement == "create index posts_user" {
			t.Fatal("nothing after the failing migration should run")
		}
	}
}

func TestPlannerRejectsBrokenPlans(t *testing.T) {
	planner := migrate.Planner{}
	_, err := planner.Plan([]migrate.Migration{
		{Version: 1, Name: "one"},
		{Version: 1, Name: "one again"},
	})
	if !errors.Is(err, migrate.ErrDuplicateVersion) {
		t.Fatalf("duplicate error = %v", err)
	}
	_, err = planner.Plan([]migrate.Migration{{Version: 0, Name: "zero"}})
	if !errors.Is(err, migrate.ErrInvalidVersion) {
		t.Fatalf("invalid version error = %v", err)
	}
}

func TestStateRoundTrips(t *testing.T) {
	path := filepath.Join(t.TempDir(), "nested", "state.json")
	store := migrate.NewFileStore(path)
	want := migrate.State{Applied: []int{1, 2}, Failed: &migrate.Failure{Version: 3, Err: "boom"}}
	if err := store.Save(want); err != nil {
		t.Fatalf("Save: %v", err)
	}
	got, err := migrate.NewFileStore(path).Load()
	if err != nil {
		t.Fatalf("Load: %v", err)
	}
	if len(got.Applied) != 2 || got.Applied[0] != 1 || got.Applied[1] != 2 {
		t.Fatalf("Applied = %v, want [1 2]", got.Applied)
	}
	if got.Failed == nil || got.Failed.Version != 3 || got.Failed.Err != "boom" {
		t.Fatalf("Failed = %+v", got.Failed)
	}
}
