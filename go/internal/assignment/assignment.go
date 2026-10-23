package assignment

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

const (
	StatusCreated = "created"
	StatusRunning = "running"
	StatusIdle    = "idle"
)

type Assignment struct {
	ID             string `json:"id"`
	Name           string `json:"name"`
	Agent          string `json:"agent"`
	AgentSessionID string `json:"agent_session_id,omitempty"`
	Workdir        string `json:"workdir"`
	Status         string `json:"status"`
	CreatedAt      string `json:"created_at"`
	UpdatedAt      string `json:"updated_at"`
	LastOpenedAt   string `json:"last_opened_at,omitempty"`
}

type Store struct {
	Workdir string
	Dir     string
}

func Open(workdir string) (*Store, error) {
	abs, err := filepath.Abs(workdir)
	if err != nil {
		return nil, err
	}
	dir := filepath.Join(abs, ".protoagent", "assignments")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	return &Store{Workdir: abs, Dir: dir}, nil
}

func NewID() string {
	b := make([]byte, 4)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func (s *Store) path(nameOrID string) string {
	return filepath.Join(s.Dir, nameOrID+".json")
}

func (s *Store) Save(a *Assignment) error {
	a.UpdatedAt = time.Now().Format(time.RFC3339)
	data, err := json.MarshalIndent(a, "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(s.path(a.ID), data, 0o644); err != nil {
		return err
	}
	if err := upsertIndex(a); err != nil {
		return err
	}
	return nil
}

func (s *Store) List() ([]Assignment, error) {
	entries, err := os.ReadDir(s.Dir)
	if err != nil {
		return nil, err
	}
	var out []Assignment
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".json") {
			continue
		}
		data, err := os.ReadFile(filepath.Join(s.Dir, e.Name()))
		if err != nil {
			continue
		}
		var a Assignment
		if json.Unmarshal(data, &a) != nil || a.ID == "" {
			continue
		}
		out = append(out, a)
	}
	sort.Slice(out, func(i, j int) bool {
		return out[i].UpdatedAt > out[j].UpdatedAt
	})
	return out, nil
}

func (s *Store) Get(nameOrID string) (*Assignment, error) {
	if data, err := os.ReadFile(s.path(nameOrID)); err == nil {
		var a Assignment
		if json.Unmarshal(data, &a) == nil && a.ID != "" {
			return &a, nil
		}
	}
	list, err := s.List()
	if err != nil {
		return nil, err
	}
	for i := range list {
		if list[i].Name == nameOrID {
			return &list[i], nil
		}
	}
	return nil, fmt.Errorf("assignment %q not found", nameOrID)
}

func (s *Store) NameTaken(name string) bool {
	list, _ := s.List()
	for i := range list {
		if list[i].Name == name {
			return true
		}
	}
	return false
}

func (s *Store) Delete(nameOrID string) error {
	a, err := s.Get(nameOrID)
	if err != nil {
		return err
	}
	if err := os.Remove(s.path(a.ID)); err != nil {
		return err
	}
	return removeFromIndex(s.Workdir, a.ID)
}
