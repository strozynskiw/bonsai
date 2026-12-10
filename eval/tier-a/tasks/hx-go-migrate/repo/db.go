package migrate

// Database applies migration statements.
type Database interface {
	Exec(statement string) error
}

// MemDB is an in-memory Database for tests and dry runs.
type MemDB struct {
	executed []string
	failing  map[string]error
}

// NewMemDB returns an empty in-memory database.
func NewMemDB() *MemDB {
	return &MemDB{failing: make(map[string]error)}
}

// Exec records statement unless it is configured to fail.
func (db *MemDB) Exec(statement string) error {
	if err, ok := db.failing[statement]; ok {
		return err
	}
	db.executed = append(db.executed, statement)
	return nil
}

// Executed returns the statements that ran, in order.
func (db *MemDB) Executed() []string {
	return append([]string(nil), db.executed...)
}

// FailOn makes Exec return err for statement.
func (db *MemDB) FailOn(statement string, err error) {
	db.failing[statement] = err
}

// ClearFailure lets statement run again.
func (db *MemDB) ClearFailure(statement string) {
	delete(db.failing, statement)
}
