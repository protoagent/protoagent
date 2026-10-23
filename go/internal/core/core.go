package core

import (
	"fmt"
	"os"
	"path/filepath"
	"time"

	"protoagent/internal/agent"
	"protoagent/internal/assignment"
	"protoagent/internal/client"
	"protoagent/internal/protocol"
	"protoagent/internal/term"
)

type Row struct {
	assignment.Assignment
	DaemonStatus string `json:"daemon_status"`
}

func effectiveStatus(a assignment.Assignment, daemon map[string]string) string {
	if s, ok := daemon[a.ID]; ok {
		return s
	}
	return a.Status
}

func CreateAssignment(workdir, name, agentStr string) (assignment.Assignment, error) {
	st, err := assignment.Open(workdir)
	if err != nil {
		return assignment.Assignment{}, err
	}
	if name == "" {
		return assignment.Assignment{}, fmt.Errorf("name is required")
	}
	if st.NameTaken(name) {
		return assignment.Assignment{}, fmt.Errorf("assignment %q already exists", name)
	}
	ag, err := agent.Parse(agentStr)
	if err != nil {
		return assignment.Assignment{}, err
	}
	marker, _ := ag.Snapshot(st.Workdir)
	asg := assignment.Assignment{
		ID:        assignment.NewID(),
		Name:      name,
		Agent:     agentStr,
		Workdir:   st.Workdir,
		Status:    assignment.StatusCreated,
		CreatedAt: time.Now().Format(time.RFC3339),
	}
	if err := st.Save(&asg); err != nil {
		return assignment.Assignment{}, err
	}
	conn, err := client.New()
	if err != nil {
		return assignment.Assignment{}, err
	}
	defer conn.Close()
	if _, err := conn.Create(asg.ID, ag.LaunchCommand(), st.Workdir); err != nil {
		asg.Status = "failed"
		_ = st.Save(&asg)
		return assignment.Assignment{}, fmt.Errorf("start failed: %w", err)
	}
	if id, err := ag.DiscoverNew(st.Workdir, marker, 15*time.Second); err == nil {
		asg.AgentSessionID = id
		asg.Status = assignment.StatusRunning
		_ = st.Save(&asg)
	}
	return asg, nil
}

func DeleteAssignment(workdir, nameOrID string) error {
	st, err := assignment.Open(workdir)
	if err != nil {
		return err
	}
	asg, err := st.Get(nameOrID)
	if err != nil {
		return err
	}
	if conn, err := client.New(); err == nil {
		_, _ = conn.Do(protocol.ActionDelete, map[string]any{"id": asg.ID})
		conn.Close()
	}
	return st.Delete(asg.ID)
}

func StopAssignment(id string) error {
	conn, err := client.New()
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = conn.Do(protocol.ActionStop, map[string]any{"id": id})
	return err
}

func daemonStatusMap() map[string]string {
	m := map[string]string{}
	conn, err := client.New()
	if err != nil {
		return m
	}
	defer conn.Close()
	infos, err := conn.List()
	if err != nil {
		return m
	}
	for _, in := range infos {
		m[in.Name] = in.Status
	}
	return m
}

func AssignmentsWithStatus(workdir string) ([]Row, error) {
	st, err := assignment.Open(workdir)
	if err != nil {
		return nil, err
	}
	list, err := st.List()
	if err != nil {
		return nil, err
	}
	daemon := daemonStatusMap()
	rows := make([]Row, 0, len(list))
	for _, a := range list {
		rows = append(rows, Row{Assignment: a, DaemonStatus: effectiveStatus(a, daemon)})
	}
	return rows, nil
}

func EnsureRunning(workdir, nameOrID string) (assignment.Assignment, error) {
	st, err := assignment.Open(workdir)
	if err != nil {
		return assignment.Assignment{}, err
	}
	asg, err := st.Get(nameOrID)
	if err != nil {
		return assignment.Assignment{}, err
	}
	conn, err := client.New()
	if err != nil {
		return assignment.Assignment{}, err
	}
	defer conn.Close()
	infos, err := conn.List()
	if err != nil {
		return assignment.Assignment{}, err
	}
	running, exists := false, false
	for _, in := range infos {
		if in.Name != asg.ID {
			continue
		}
		exists = true
		running = in.Status == protocol.StatusRunning
		break
	}
	if running {
		return *asg, nil
	}
	if exists {
		_, _ = conn.Do(protocol.ActionDelete, map[string]any{"id": asg.ID})
	}
	ag, err := agent.Parse(asg.Agent)
	if err != nil {
		return assignment.Assignment{}, err
	}
	if _, err := conn.Create(asg.ID, ag.ResumeCommand(asg.AgentSessionID), asg.Workdir); err != nil {
		return assignment.Assignment{}, err
	}
	asg.LastOpenedAt = time.Now().Format(time.RFC3339)
	asg.Status = assignment.StatusRunning
	_ = st.Save(asg)
	return *asg, nil
}

func OpenInTerminal(workdir, nameOrID string) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	abs, err := filepath.Abs(workdir)
	if err != nil {
		return err
	}
	spawned, err := term.TrySpawnWindow(abs, []string{
		exe, "attach", nameOrID, "--workdir", abs,
	})
	if err != nil {
		return err
	}
	if !spawned {
		return fmt.Errorf("terminal emulator not found (install xterm/gnome-terminal/kitty/alacritty)")
	}
	return nil
}
