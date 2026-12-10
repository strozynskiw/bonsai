package migrate

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
)

// Failure describes the migration that stopped a run.
type Failure struct {
	Version int    `json:"version"`
	Err     string `json:"err"`
}

// State is what the store remembers between runs.
type State struct {
	Applied []int    `json:"applied"`
	Failed  *Failure `json:"failed,omitempty"`
}

// markApplied records version once, keeping Applied ascending.
func (s *State) markApplied(version int) {
	for _, applied := range s.Applied {
		if applied == version {
			return
		}
	}
	s.Applied = append(s.Applied, version)
	sort.Ints(s.Applied)
}

// isApplied reports whether version completed.
func (s *State) isApplied(version int) bool {
	for _, applied := range s.Applied {
		if applied == version {
			return true
		}
	}
	return false
}

// clearFailed forgets a failure record for version.
func (s *State) clearFailed(version int) {
	if s.Failed != nil && s.Failed.Version == version {
		s.Failed = nil
	}
}

// FileStore keeps migration state in a JSON file.
type FileStore struct {
	path string
}

// NewFileStore returns a store backed by path.
func NewFileStore(path string) *FileStore { return &FileStore{path: path} }

// Load reads the state. A missing file is an empty state.
func (s *FileStore) Load() (State, error) {
	data, err := os.ReadFile(s.path)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			return State{}, nil
		}
		return State{}, fmt.Errorf("migrate: reading state: %w", err)
	}
	var state State
	if err := json.Unmarshal(data, &state); err != nil {
		return State{}, fmt.Errorf("migrate: decoding state: %w", err)
	}
	return state, nil
}

// Save replaces the state file atomically.
func (s *FileStore) Save(state State) error {
	data, err := json.MarshalIndent(state, "", "  ")
	if err != nil {
		return fmt.Errorf("migrate: encoding state: %w", err)
	}
	dir := filepath.Dir(s.path)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return fmt.Errorf("migrate: creating state directory: %w", err)
	}
	temp, err := os.CreateTemp(dir, ".state-*")
	if err != nil {
		return fmt.Errorf("migrate: writing state: %w", err)
	}
	name := temp.Name()
	if _, err := temp.Write(append(data, '\n')); err != nil {
		temp.Close()
		os.Remove(name)
		return fmt.Errorf("migrate: writing state: %w", err)
	}
	if err := temp.Close(); err != nil {
		os.Remove(name)
		return fmt.Errorf("migrate: writing state: %w", err)
	}
	if err := os.Rename(name, s.path); err != nil {
		os.Remove(name)
		return fmt.Errorf("migrate: replacing state: %w", err)
	}
	return nil
}
