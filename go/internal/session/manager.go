package session

import (
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"sync"
	"syscall"
	"time"

	"github.com/creack/pty"

	"protoagent/internal/protocol"
)

type Config struct {
	Dir string
}

type Session struct {
	Info protocol.SessionInfo

	cmd     *exec.Cmd
	ptyFile *os.File
	ptyMu   sync.Mutex
	logFile *os.File
	done    chan struct{}
	subs    map[chan protocol.Event]struct{}
	subMu   sync.Mutex

	mgr *Manager
}

func (s *Session) Write(data []byte) error {
	s.ptyMu.Lock()
	defer s.ptyMu.Unlock()
	if s.ptyFile == nil {
		return fmt.Errorf("session %q is not running", s.Info.ID)
	}
	_, err := s.ptyFile.Write(data)
	return err
}

func (s *Session) Resize(cols, rows int) error {
	s.ptyMu.Lock()
	defer s.ptyMu.Unlock()
	if s.ptyFile == nil {
		return fmt.Errorf("session %q is not running", s.Info.ID)
	}
	return pty.Setsize(s.ptyFile, &pty.Winsize{Cols: uint16(cols), Rows: uint16(rows)})
}

func (m *Manager) Write(key string, data []byte) error {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return err
	}
	return s.Write(data)
}

func (m *Manager) Resize(key string, cols, rows int) error {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return err
	}
	return s.Resize(cols, rows)
}

type Manager struct {
	mu       sync.Mutex
	dir      string
	sessions map[string]*Session
	order    []string
}

func NewManager(dir string) (*Manager, error) {
	m := &Manager{
		dir:      dir,
		sessions: make(map[string]*Session),
	}
	if err := os.MkdirAll(filepath.Join(dir, "logs"), 0o755); err != nil {
		return nil, err
	}
	return m, m.load()
}

func (m *Manager) storePath() string {
	return filepath.Join(m.dir, "sessions.json")
}

func (m *Manager) load() error {
	data, err := os.ReadFile(m.storePath())
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return err
	}
	var infos []protocol.SessionInfo
	if err := json.Unmarshal(data, &infos); err != nil {
		return nil
	}
	for _, info := range infos {
		if info.Status == protocol.StatusRunning {
			info.Status = protocol.StatusStopped
			info.ExitCode = -1
			info.FinishedAt = time.Now().Format(time.RFC3339)
			info.PID = 0
		}
		s := &Session{
			Info: info,
			subs: make(map[chan protocol.Event]struct{}),
			mgr:  m,
		}
		m.sessions[info.ID] = s
		m.order = append(m.order, info.ID)
	}
	return nil
}

func (m *Manager) persistLocked() {
	infos := make([]protocol.SessionInfo, 0, len(m.order))
	for _, id := range m.order {
		infos = append(infos, m.sessions[id].Info)
	}
	data, _ := json.MarshalIndent(infos, "", " ")
	_ = os.WriteFile(m.storePath(), data, 0o644)
}

func (m *Manager) logPath(id string) string {
	return filepath.Join(m.dir, "logs", id+".log")
}

func newID() string {
	b := make([]byte, 4)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func (m *Manager) Create(name, cmdline, workdir string) (protocol.SessionInfo, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if name == "" || cmdline == "" {
		return protocol.SessionInfo{}, fmt.Errorf("name and cmd are required")
	}
	for _, id := range m.order {
		if m.sessions[id].Info.Name == name {
			return protocol.SessionInfo{}, fmt.Errorf("session %q already exists", name)
		}
	}
	if workdir == "" {
		workdir, _ = os.Getwd()
	}
	if abs, err := filepath.Abs(workdir); err == nil {
		workdir = abs
	}
	if st, err := os.Stat(workdir); err != nil || !st.IsDir() {
		return protocol.SessionInfo{}, fmt.Errorf("workdir %q is not a directory", workdir)
	}

	info := protocol.SessionInfo{
		ID:      newID(),
		Name:    name,
		Cmd:     cmdline,
		Workdir: workdir,
		Status:  protocol.StatusStopped,
	}
	s := &Session{
		Info: info,
		subs: make(map[chan protocol.Event]struct{}),
		mgr:  m,
	}
	m.sessions[info.ID] = s
	m.order = append(m.order, info.ID)
	m.persistLocked()

	if err := m.startLocked(s); err != nil {
		s.Info.Status = protocol.StatusFailed
		s.Info.ExitCode = -1
		s.Info.FinishedAt = time.Now().Format(time.RFC3339)
		m.persistLocked()
		return s.Info, fmt.Errorf("start failed: %w", err)
	}
	return s.Info, nil
}

func (m *Manager) startLocked(s *Session) error {
	cmd := exec.Command("sh", "-c", s.Info.Cmd)
	cmd.Dir = s.Info.Workdir
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	cmd.Env = os.Environ()
	cmd.Env = append(cmd.Env, "TERM=xterm-256color")

	logFile, err := os.Create(m.logPath(s.Info.ID))
	if err != nil {
		return err
	}

	ptmx, err := pty.Start(cmd)
	if err != nil {
		logFile.Close()
		return err
	}

	s.cmd = cmd
	s.ptyFile = ptmx
	s.logFile = logFile
	s.done = make(chan struct{})
	s.Info.Status = protocol.StatusRunning
	s.Info.ExitCode = 0
	s.Info.PID = cmd.Process.Pid
	s.Info.StartedAt = time.Now().Format(time.RFC3339)
	s.Info.FinishedAt = ""
	m.persistLocked()

	go s.readLoop()
	return nil
}

func (s *Session) broadcast(ev protocol.Event) {
	s.subMu.Lock()
	defer s.subMu.Unlock()
	for ch := range s.subs {
		select {
		case ch <- ev:
		default:
		}
	}
}

func (s *Session) readLoop() {
	defer close(s.done)
	buf := make([]byte, 8192)
	for {
		n, err := s.ptyFile.Read(buf)
		if n > 0 {
			_, _ = s.logFile.Write(buf[:n])
			s.broadcast(protocol.Event{
				Type:      protocol.EventOutput,
				SessionID: s.Info.ID,
				Data:      base64.StdEncoding.EncodeToString(buf[:n]),
			})
		}
		if err != nil {
			if err != io.EOF {
				fmt.Fprintf(s.logFile, "\r\n[sessmgr] read error: %v\r\n", err)
			}
			break
		}
	}
	s.ptyMu.Lock()
	s.ptyFile.Close()
	s.ptyFile = nil
	s.ptyMu.Unlock()

	exitCode := 0
	if s.cmd.ProcessState != nil {
		exitCode = s.cmd.ProcessState.ExitCode()
	}
	status := protocol.StatusStopped
	if exitCode != 0 {
		status = protocol.StatusFailed
	}
	s.Info.Status = status
	s.Info.ExitCode = exitCode
	s.Info.FinishedAt = time.Now().Format(time.RFC3339)
	s.Info.PID = 0
	s.logFile.Close()
	s.mgr.mu.Lock()
	s.mgr.persistLocked()
	s.mgr.mu.Unlock()
	s.broadcast(protocol.Event{
		Type:      protocol.EventStatus,
		SessionID: s.Info.ID,
		Status:    status,
		ExitCode:  exitCode,
	})
}

func (m *Manager) get(id string) (*Session, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sessions[id]
	if !ok {
		return nil, fmt.Errorf("session %q not found", id)
	}
	return s, nil
}

func (m *Manager) GetByNameOrID(key string) (*Session, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if s, ok := m.sessions[key]; ok {
		return s, nil
	}
	for _, id := range m.order {
		if m.sessions[id].Info.Name == key {
			return m.sessions[id], nil
		}
	}
	return nil, fmt.Errorf("session %q not found", key)
}

func (m *Manager) Stop(key string) error {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return err
	}
	m.mu.Lock()
	running := s.Info.Status == protocol.StatusRunning
	m.mu.Unlock()
	if !running {
		return fmt.Errorf("session %q is not running", key)
	}
	return s.stopProcess()
}

func (s *Session) stopProcess() error {
	pid := s.Info.PID
	if pid <= 0 {
		return nil
	}
	_ = syscall.Kill(-pid, syscall.SIGTERM)
	select {
	case <-s.done:
	case <-time.After(5 * time.Second):
		_ = syscall.Kill(-pid, syscall.SIGKILL)
		select {
		case <-s.done:
		case <-time.After(3 * time.Second):
		}
	}
	return nil
}

func (m *Manager) Restart(key string) error {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return err
	}
	m.mu.Lock()
	if s.Info.Status == protocol.StatusRunning {
		m.mu.Unlock()
		if err := s.stopProcess(); err != nil {
			return err
		}
		m.mu.Lock()
	}
	s.Info.Status = protocol.StatusRestarting
	s.broadcast(protocol.Event{
		Type:      protocol.EventStatus,
		SessionID: s.Info.ID,
		Status:    protocol.StatusRestarting,
	})
	err = m.startLocked(s)
	if err != nil {
		s.Info.Status = protocol.StatusFailed
		s.Info.ExitCode = -1
		s.Info.FinishedAt = time.Now().Format(time.RFC3339)
		m.persistLocked()
	}
	m.mu.Unlock()
	return err
}

func (m *Manager) Delete(key string) error {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return err
	}
	m.mu.Lock()
	running := s.Info.Status == protocol.StatusRunning
	m.mu.Unlock()
	if running {
		_ = s.stopProcess()
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.sessions, s.Info.ID)
	for i, id := range m.order {
		if id == s.Info.ID {
			m.order = append(m.order[:i], m.order[i+1:]...)
			break
		}
	}
	m.persistLocked()
	_ = os.Remove(m.logPath(s.Info.ID))
	return nil
}

func (m *Manager) List() []protocol.SessionInfo {
	m.mu.Lock()
	defer m.mu.Unlock()
	infos := make([]protocol.SessionInfo, 0, len(m.order))
	for _, id := range m.order {
		infos = append(infos, m.sessions[id].Info)
	}
	sort.Slice(infos, func(i, j int) bool { return infos[i].Name < infos[j].Name })
	return infos
}

func (m *Manager) LogPath(key string) (string, error) {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return "", err
	}
	return m.logPath(s.Info.ID), nil
}

func (m *Manager) LogTail(key string, maxBytes int64) ([]byte, error) {
	path, err := m.LogPath(key)
	if err != nil {
		return nil, err
	}
	f, err := os.Open(path)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil {
		return nil, err
	}
	if st.Size() > maxBytes {
		_, _ = f.Seek(-maxBytes, io.SeekEnd)
	} else {
		_, _ = f.Seek(0, io.SeekStart)
	}
	return io.ReadAll(f)
}

func (s *Session) Subscribe() (<-chan protocol.Event, func()) {
	ch := make(chan protocol.Event, 256)
	s.subMu.Lock()
	s.subs[ch] = struct{}{}
	s.subMu.Unlock()
	return ch, func() {
		s.subMu.Lock()
		delete(s.subs, ch)
		s.subMu.Unlock()
	}
}

func (m *Manager) Subscribe(key string) (<-chan protocol.Event, func(), error) {
	s, err := m.GetByNameOrID(key)
	if err != nil {
		return nil, nil, err
	}
	ch, cancel := s.Subscribe()
	return ch, cancel, nil
}

func (m *Manager) Shutdown() {
	for _, info := range m.List() {
		if info.Status == protocol.StatusRunning {
			if s, err := m.GetByNameOrID(info.ID); err == nil {
				_ = syscall.Kill(-info.PID, syscall.SIGTERM)
				_ = s
			}
		}
	}
}
