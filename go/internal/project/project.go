package project

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"protoagent/internal/assignment"
)

type Info struct {
	Name        string `json:"name"`
	Description string `json:"description,omitempty"`
}

func MarkerDir(workdir string) string {
	return filepath.Join(workdir, ".protoagent")
}

func InfoPath(workdir string) string {
	return filepath.Join(MarkerDir(workdir), "project.json")
}

func Exists(workdir string) bool {
	st, err := os.Stat(InfoPath(workdir))
	return err == nil && !st.IsDir()
}

func Load(workdir string) (Info, error) {
	data, err := os.ReadFile(InfoPath(workdir))
	if err != nil {
		return Info{}, err
	}
	var info Info
	if err := json.Unmarshal(data, &info); err != nil {
		return Info{}, err
	}
	if info.Name == "" {
		info.Name = filepath.Base(workdir)
	}
	return info, nil
}

func Init(workdir, name, description string) (Info, error) {
	abs, err := filepath.Abs(workdir)
	if err != nil {
		return Info{}, err
	}
	if err := os.MkdirAll(filepath.Join(MarkerDir(abs), "assignments"), 0o755); err != nil {
		return Info{}, err
	}
	if name == "" {
		name = filepath.Base(abs)
	}
	info := Info{Name: name, Description: description}
	data, err := json.MarshalIndent(info, "", "  ")
	if err != nil {
		return Info{}, err
	}
	if err := os.WriteFile(InfoPath(abs), data, 0o644); err != nil {
		return Info{}, err
	}
	return info, nil
}

type RecentEntry struct {
	Path        string `json:"path"`
	Name        string `json:"name"`
	Description string `json:"description,omitempty"`
	LastOpened  string `json:"last_opened"`
}

type Recent struct {
	Projects []RecentEntry `json:"projects"`
}

func RecentPath() string {
	return filepath.Join(assignment.Home(), "recent.json")
}

func RecentLoad() (Recent, error) {
	r := Recent{Projects: []RecentEntry{}}
	data, err := os.ReadFile(RecentPath())
	if err != nil {
		return r, nil
	}
	_ = json.Unmarshal(data, &r)
	if r.Projects == nil {
		r.Projects = []RecentEntry{}
	}
	return r, nil
}

func RecentSave(r Recent) error {
	if err := os.MkdirAll(assignment.Home(), 0o755); err != nil {
		return err
	}
	data, err := json.MarshalIndent(r, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(RecentPath(), data, 0o644)
}

func RecentAdd(workdir string, info Info) error {
	abs, err := filepath.Abs(workdir)
	if err != nil {
		return err
	}
	r, err := RecentLoad()
	if err != nil {
		return err
	}
	entry := RecentEntry{
		Path:        abs,
		Name:        info.Name,
		Description: info.Description,
		LastOpened:  time.Now().Format(time.RFC3339),
	}
	out := r.Projects[:0]
	for _, e := range r.Projects {
		if e.Path != abs {
			out = append(out, e)
		}
	}
	r.Projects = append(out, entry)
	sort.Slice(r.Projects, func(i, j int) bool {
		return r.Projects[i].LastOpened > r.Projects[j].LastOpened
	})
	if len(r.Projects) > 20 {
		r.Projects = r.Projects[:20]
	}
	return RecentSave(r)
}

func ValidateWorkdir(path string) (string, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	st, err := os.Stat(abs)
	if err != nil || !st.IsDir() {
		return "", fmt.Errorf("not a directory: %s", abs)
	}
	if !Exists(abs) {
		return "", fmt.Errorf("no .protoagent in %s", abs)
	}
	return abs, nil
}

func TitleFromPath(path string) string {
	base := filepath.Base(strings.TrimRight(path, "/"))
	if base == "" || base == "/" {
		return path
	}
	return base
}
