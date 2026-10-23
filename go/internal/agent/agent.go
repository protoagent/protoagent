package agent

import (
	"database/sql"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

type Agent string

const (
	Claude   Agent = "claude"
	Opencode Agent = "opencode"
)

func Parse(s string) (Agent, error) {
	switch Agent(s) {
	case Claude:
		return Claude, nil
	case Opencode:
		return Opencode, nil
	}
	return "", fmt.Errorf("unknown agent %q (want claude|opencode)", s)
}

func (a Agent) Valid() bool {
	return a == Claude || a == Opencode
}

func (a Agent) LaunchCommand() string {
	return string(a)
}

func (a Agent) ResumeCommand(sessionID string) string {
	if sessionID == "" {
		return a.LaunchCommand()
	}
	switch a {
	case Claude:
		return fmt.Sprintf("claude --resume %s", sessionID)
	case Opencode:
		return fmt.Sprintf("opencode --session %s", sessionID)
	}
	return string(a)
}

func claudeProjectsDir() string {
	if v := os.Getenv("CLAUDE_CONFIG_DIR"); v != "" {
		return filepath.Join(v, "projects")
	}
	home, _ := os.UserHomeDir()
	return filepath.Join(home, ".claude", "projects")
}

func encodeClaudePath(workdir string) string {
	return strings.ReplaceAll(workdir, "/", "-")
}

func opencodeDBPath() string {
	dataHome := os.Getenv("XDG_DATA_HOME")
	if dataHome == "" {
		home, _ := os.UserHomeDir()
		dataHome = filepath.Join(home, ".local", "share")
	}
	return filepath.Join(dataHome, "opencode", "opencode.db")
}

type Marker struct {
	Kind string
	Path string
	Time int64
}

func (a Agent) Snapshot(workdir string) (Marker, error) {
	switch a {
	case Claude:
		dir := filepath.Join(claudeProjectsDir(), encodeClaudePath(workdir))
		entries, err := os.ReadDir(dir)
		if err != nil {
			return Marker{Kind: "none"}, nil
		}
		var newest string
		var newestTime int64
		for _, e := range entries {
			if e.IsDir() || !strings.HasSuffix(e.Name(), ".jsonl") {
				continue
			}
			info, err := e.Info()
			if err != nil {
				continue
			}
			if mt := info.ModTime().UnixNano(); mt > newestTime {
				newestTime = mt
				newest = e.Name()
			}
		}
		return Marker{Kind: "claude-file", Path: newest, Time: newestTime}, nil

	case Opencode:
		db, err := openOpencodeDB()
		if err != nil {
			return Marker{Kind: "none"}, nil
		}
		defer db.Close()
		var t int64
		err = db.QueryRow(`SELECT COALESCE(MAX(time_created),0) FROM session WHERE directory=?`, workdir).Scan(&t)
		if err != nil {
			return Marker{Kind: "none"}, nil
		}
		return Marker{Kind: "opencode-db", Time: t}, nil
	}
	return Marker{}, fmt.Errorf("unsupported agent")
}

func (a Agent) DiscoverNew(workdir string, before Marker, timeout time.Duration) (string, error) {
	deadline := time.Now().Add(timeout)
	for {
		id, err := a.probeNew(workdir, before)
		if err != nil {
			return "", err
		}
		if id != "" {
			return id, nil
		}
		if time.Now().After(deadline) {
			return "", fmt.Errorf("timed out waiting for %s session id", a)
		}
		time.Sleep(500 * time.Millisecond)
	}
}

func (a Agent) probeNew(workdir string, before Marker) (string, error) {
	switch a {
	case Claude:
		dir := filepath.Join(claudeProjectsDir(), encodeClaudePath(workdir))
		entries, err := os.ReadDir(dir)
		if err != nil {
			return "", nil
		}
		var names []string
		for _, e := range entries {
			if e.IsDir() || !strings.HasSuffix(e.Name(), ".jsonl") {
				continue
			}
			info, err := e.Info()
			if err != nil {
				continue
			}
			mt := info.ModTime().UnixNano()
			if mt > before.Time && e.Name() != before.Path {
				names = append(names, e.Name())
			}
		}
		if len(names) == 0 {
			return "", nil
		}
		sort.Strings(names)
		name := names[len(names)-1]
		return strings.TrimSuffix(name, ".jsonl"), nil

	case Opencode:
		if before.Kind != "opencode-db" {
			return "", nil
		}
		db, err := openOpencodeDB()
		if err != nil {
			return "", nil
		}
		defer db.Close()
		var id string
		err = db.QueryRow(`SELECT id FROM session WHERE directory=? AND time_created>? ORDER BY time_created DESC LIMIT 1`, workdir, before.Time).Scan(&id)
		if err != nil {
			return "", nil
		}
		return id, nil
	}
	return "", fmt.Errorf("unsupported agent")
}

func (a Agent) ExistingSessions(workdir string) ([]string, error) {
	switch a {
	case Claude:
		dir := filepath.Join(claudeProjectsDir(), encodeClaudePath(workdir))
		entries, err := os.ReadDir(dir)
		if err != nil {
			return nil, nil
		}
		var ids []string
		for _, e := range entries {
			if !e.IsDir() && strings.HasSuffix(e.Name(), ".jsonl") {
				ids = append(ids, strings.TrimSuffix(e.Name(), ".jsonl"))
			}
		}
		return ids, nil
	case Opencode:
		db, err := openOpencodeDB()
		if err != nil {
			return nil, err
		}
		defer db.Close()
		rows, err := db.Query(`SELECT id FROM session WHERE directory=? ORDER BY time_created DESC`, workdir)
		if err != nil {
			return nil, nil
		}
		defer rows.Close()
		var ids []string
		for rows.Next() {
			var id string
			if rows.Scan(&id) == nil {
				ids = append(ids, id)
			}
		}
		return ids, nil
	}
	return nil, fmt.Errorf("unsupported agent")
}

func openOpencodeDB() (*sql.DB, error) {
	return openSQLite(opencodeDBPath())
}
