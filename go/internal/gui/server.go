package gui

import (
	"encoding/json"
	"fmt"
	"io/fs"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"

	"protoagent/internal/assignment"
	"protoagent/internal/core"
	"protoagent/internal/project"
)

type Server struct {
	ln net.Listener
}

func Run() error {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return err
	}
	s := &Server{ln: ln}
	url := fmt.Sprintf("http://%s/", ln.Addr())
	if err := openAppWindow(url); err != nil {
		ln.Close()
		return err
	}
	mux := http.NewServeMux()
	s.routes(mux)
	srv := &http.Server{Handler: mux}
	return srv.Serve(ln)
}

func (s *Server) routes(mux *http.ServeMux) {
	webRoot, err := fs.Sub(webFS, "web")
	if err != nil {
		panic(err)
	}
	mux.Handle("/", http.FileServer(http.FS(webRoot)))
	mux.HandleFunc("GET /api/recents", s.handleRecents)
	mux.HandleFunc("POST /api/pick", s.handlePick)
	mux.HandleFunc("POST /api/open", s.handleOpen)
	mux.HandleFunc("POST /api/init", s.handleInit)
	mux.HandleFunc("GET /api/state", s.handleState)
	mux.HandleFunc("POST /api/assignments/create", s.handleCreate)
	mux.HandleFunc("POST /api/assignments/open", s.handleOpenAssignment)
	mux.HandleFunc("POST /api/assignments/stop", s.handleStop)
	mux.HandleFunc("POST /api/assignments/delete", s.handleDelete)
	mux.HandleFunc("GET /api/ws", s.handleWS)
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}

func writeErr(w http.ResponseWriter, code int, err error) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(map[string]any{"error": err.Error()})
}

func (s *Server) handleRecents(w http.ResponseWriter, r *http.Request) {
	rec, _ := project.RecentLoad()
	writeJSON(w, rec)
}

func (s *Server) handlePick(w http.ResponseWriter, r *http.Request) {
	path, err := pickFolder()
	if err != nil {
		writeErr(w, 500, err)
		return
	}
	writeJSON(w, map[string]any{"path": path})
}

func (s *Server) handleOpen(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Path string `json:"path"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	abs, err := project.ValidateWorkdir(req.Path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	info, err := project.Load(abs)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	if err := project.RecentAdd(abs, info); err != nil {
		writeErr(w, 500, err)
		return
	}
	rows, _ := core.AssignmentsWithStatus(abs)
	writeJSON(w, map[string]any{"path": abs, "project": info, "assignments": rows})
}

func (s *Server) handleInit(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Path        string `json:"path"`
		Name        string `json:"name"`
		Description string `json:"description"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	abs, err := filepath.Abs(req.Path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	if st, err := os.Stat(abs); err != nil || !st.IsDir() {
		writeErr(w, 400, fmt.Errorf("not a directory: %s", abs))
		return
	}
	info, err := project.Init(abs, req.Name, req.Description)
	if err != nil {
		writeErr(w, 500, err)
		return
	}
	_ = project.RecentAdd(abs, info)
	writeJSON(w, map[string]any{"path": abs, "project": info})
}

func (s *Server) handleState(w http.ResponseWriter, r *http.Request) {
	path := r.URL.Query().Get("path")
	abs, err := project.ValidateWorkdir(path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	info, err := project.Load(abs)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	rows, _ := core.AssignmentsWithStatus(abs)
	writeJSON(w, map[string]any{"path": abs, "project": info, "assignments": rows})
}

func (s *Server) handleCreate(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Path  string `json:"path"`
		Name  string `json:"name"`
		Agent string `json:"agent"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	abs, err := project.ValidateWorkdir(req.Path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	asg, err := core.CreateAssignment(abs, strings.TrimSpace(req.Name), req.Agent)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	writeJSON(w, map[string]any{"assignment": asg})
}

func (s *Server) handleOpenAssignment(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Path string `json:"path"`
		Name string `json:"name"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	abs, err := project.ValidateWorkdir(req.Path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	if _, err := core.EnsureRunning(abs, req.Name); err != nil {
		writeErr(w, 400, err)
		return
	}
	if err := core.OpenInTerminal(abs, req.Name); err != nil {
		writeErr(w, 500, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true})
}

func (s *Server) handleStop(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Path string `json:"path"`
		Name string `json:"name"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	abs, err := project.ValidateWorkdir(req.Path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	st, err := assignment.Open(abs)
	if err != nil {
		writeErr(w, 500, err)
		return
	}
	asg, err := st.Get(req.Name)
	if err != nil {
		writeErr(w, 404, err)
		return
	}
	if err := core.StopAssignment(asg.ID); err != nil {
		writeErr(w, 400, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true})
}

func (s *Server) handleDelete(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Path string `json:"path"`
		Name string `json:"name"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	abs, err := project.ValidateWorkdir(req.Path)
	if err != nil {
		writeErr(w, 400, err)
		return
	}
	if err := core.DeleteAssignment(abs, req.Name); err != nil {
		writeErr(w, 400, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true})
}

var pickMu sync.Mutex

func pickFolder() (string, error) {
	pickMu.Lock()
	defer pickMu.Unlock()
	zenity, err := exec.LookPath("zenity")
	if err != nil {
		return "", fmt.Errorf("zenity not installed — cannot open folder dialog")
	}
	cmd := exec.Command(zenity, "--file-selection", "--directory",
		"--title", "Выберите папку проекта protoagent")
	out, err := cmd.Output()
	if err != nil {
		if _, ok := err.(*exec.ExitError); ok {
			return "", nil
		}
		return "", err
	}
	path := strings.TrimSpace(string(out))
	if path == "" {
		return "", nil
	}
	return path, nil
}
