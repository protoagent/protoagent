package assignment

import (
	"encoding/json"
	"os"
	"path/filepath"
	"sort"
	"syscall"
	"time"
)

type IndexEntry struct {
	ID             string `json:"id"`
	Name           string `json:"name"`
	Agent          string `json:"agent"`
	AgentSessionID string `json:"agent_session_id,omitempty"`
	Workdir        string `json:"workdir"`
	Status         string `json:"status"`
	File           string `json:"file"`
	UpdatedAt      string `json:"updated_at"`
}

type Index struct {
	Version     int          `json:"version"`
	UpdatedAt   string       `json:"updated_at"`
	Assignments []IndexEntry `json:"assignments"`
}

func Home() string {
	if v := os.Getenv("PROTOAGENT_HOME"); v != "" {
		return v
	}
	home, _ := os.UserHomeDir()
	return filepath.Join(home, ".protoagent")
}

func IndexPath() string {
	return filepath.Join(Home(), "index.json")
}

func loadIndex() (*Index, error) {
	data, err := os.ReadFile(IndexPath())
	if err != nil {
		if os.IsNotExist(err) {
			return &Index{Version: 1}, nil
		}
		return nil, err
	}
	idx := &Index{Version: 1}
	if err := json.Unmarshal(data, idx); err != nil {
		return &Index{Version: 1}, nil
	}
	if idx.Assignments == nil {
		idx.Assignments = []IndexEntry{}
	}
	return idx, nil
}

func saveIndex(idx *Index) error {
	if err := os.MkdirAll(Home(), 0o755); err != nil {
		return err
	}
	idx.UpdatedAt = time.Now().Format(time.RFC3339)
	data, err := json.MarshalIndent(idx, "", "  ")
	if err != nil {
		return err
	}
	lockPath := filepath.Join(Home(), "index.lock")
	lock, err := os.OpenFile(lockPath, os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	defer lock.Close()
	if err := syscall.Flock(int(lock.Fd()), syscall.LOCK_EX); err != nil {
		return err
	}
	defer syscall.Flock(int(lock.Fd()), syscall.LOCK_UN)

	tmp := IndexPath() + ".tmp"
	if err := os.WriteFile(tmp, data, 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, IndexPath())
}

func upsertIndex(a *Assignment) error {
	idx, err := loadIndex()
	if err != nil {
		return err
	}
	entry := IndexEntry{
		ID:             a.ID,
		Name:           a.Name,
		Agent:          a.Agent,
		AgentSessionID: a.AgentSessionID,
		Workdir:        a.Workdir,
		Status:         a.Status,
		File:           filepath.Join(a.Workdir, ".protoagent", "assignments", a.ID+".json"),
		UpdatedAt:      a.UpdatedAt,
	}
	replaced := false
	for i := range idx.Assignments {
		e := &idx.Assignments[i]
		if e.ID == a.ID && e.Workdir == a.Workdir {
			idx.Assignments[i] = entry
			replaced = true
			break
		}
	}
	if !replaced {
		idx.Assignments = append(idx.Assignments, entry)
	}
	return saveIndex(idx)
}

func removeFromIndex(workdir, id string) error {
	idx, err := loadIndex()
	if err != nil {
		return err
	}
	out := idx.Assignments[:0]
	for _, e := range idx.Assignments {
		if e.ID == id && e.Workdir == workdir {
			continue
		}
		out = append(out, e)
	}
	idx.Assignments = out
	return saveIndex(idx)
}

func IndexEntries() ([]IndexEntry, error) {
	idx, err := loadIndex()
	if err != nil {
		return nil, err
	}
	sort.Slice(idx.Assignments, func(i, j int) bool {
		return idx.Assignments[i].UpdatedAt > idx.Assignments[j].UpdatedAt
	})
	return idx.Assignments, nil
}

func IndexSync() (kept, dropped, refreshed int, err error) {
	idx, err := loadIndex()
	if err != nil {
		return 0, 0, 0, err
	}
	out := idx.Assignments[:0]
	for _, e := range idx.Assignments {
		data, rerr := os.ReadFile(e.File)
		if rerr != nil {
			dropped++
			continue
		}
		var a Assignment
		if jerr := json.Unmarshal(data, &a); jerr != nil || a.ID == "" {
			dropped++
			continue
		}
		e.Name = a.Name
		e.Agent = a.Agent
		e.AgentSessionID = a.AgentSessionID
		e.Status = a.Status
		e.UpdatedAt = a.UpdatedAt
		refreshed++
		out = append(out, e)
	}
	idx.Assignments = out
	if err := saveIndex(idx); err != nil {
		return 0, dropped, 0, err
	}
	return len(idx.Assignments), dropped, refreshed, nil
}
