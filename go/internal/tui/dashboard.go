package tui

import (
	"fmt"
	"os"
	"os/exec"
	"strings"
	"time"

	"github.com/charmbracelet/bubbles/textinput"
	tea "github.com/charmbracelet/bubbletea"

	"protoagent/internal/agent"
	"protoagent/internal/assignment"
	"protoagent/internal/client"
	"protoagent/internal/protocol"
	"protoagent/internal/term"
)

type dashView int

const (
	dashList dashView = iota
	dashForm
)

type tickMsg2 time.Time

type Dashboard struct {
	workdir      string
	showAll      bool
	entries      []assignment.Assignment
	indexEntries []assignment.IndexEntry
	daemon       map[string]string
	cursor       int
	view         dashView
	confirmDel   bool
	spawning     string
	statusMsg    string
	errMsg       string
	width        int
	height       int
	form         dashFormState
}

type dashFormState struct {
	name  textinput.Model
	agent int
	focus int
}

func NewDashboard() (*Dashboard, error) {
	wd, err := os.Getwd()
	if err != nil {
		return nil, err
	}
	nameIn := textinput.New()
	nameIn.Placeholder = "my-task"
	nameIn.CharLimit = 64
	nameIn.Prompt = "name  > "
	return &Dashboard{
		workdir: wd,
		daemon:  map[string]string{},
		form:    dashFormState{name: nameIn},
	}, nil
}

func (d *Dashboard) Init() tea.Cmd {
	return tea.Batch(d.refreshCmd(), dashTick())
}

func dashTick() tea.Cmd {
	return tea.Tick(2*time.Second, func(t time.Time) tea.Msg { return tickMsg2(t) })
}

type dashDataMsg struct {
	entries []assignment.Assignment
	index   []assignment.IndexEntry
	daemon  map[string]string
	err     error
}

func (d *Dashboard) refreshCmd() tea.Cmd {
	workdir := d.workdir
	return func() tea.Msg {
		conn, err := client.New()
		if err != nil {
			return dashDataMsg{err: err}
		}
		defer conn.Close()
		infos, err := conn.List()
		if err != nil {
			return dashDataMsg{err: err}
		}
		m := map[string]string{}
		for _, in := range infos {
			m[in.Name] = in.Status
		}
		var entries []assignment.Assignment
		if st, err := assignment.Open(workdir); err == nil {
			entries, _ = st.List()
		}
		indexEntries, _ := assignment.IndexEntries()
		return dashDataMsg{entries: entries, index: indexEntries, daemon: m}
	}
}

type errMsg2 struct{ msg string }

type spawnedMsg struct{ name string }

type inlineAttachMsg struct {
	workdir string
	name    string
}

type attachDoneMsg struct{ err error }

type createdMsg struct{ name string }

func openAssignmentCmd(workdir, name string) tea.Cmd {
	return func() tea.Msg {
		exe, err := os.Executable()
		if err != nil {
			return errMsg2{err.Error()}
		}
		spawned, err := term.TrySpawnWindow(workdir, []string{exe, "attach", name, "--workdir", workdir})
		if err != nil {
			return errMsg2{"spawn terminal: " + err.Error()}
		}
		if !spawned {
			return inlineAttachMsg{workdir: workdir, name: name}
		}
		return spawnedMsg{name: name}
	}
}

func createAssignmentCmd(workdir, name, agentStr string) tea.Cmd {
	return func() tea.Msg {
		st, err := assignment.Open(workdir)
		if err != nil {
			return errMsg2{err.Error()}
		}
		if name == "" {
			return errMsg2{"name is required"}
		}
		if st.NameTaken(name) {
			return errMsg2{fmt.Sprintf("assignment %q already exists", name)}
		}
		ag, err := agent.Parse(agentStr)
		if err != nil {
			return errMsg2{err.Error()}
		}
		marker, _ := ag.Snapshot(st.Workdir)
		asg := &assignment.Assignment{
			ID:        assignment.NewID(),
			Name:      name,
			Agent:     agentStr,
			Workdir:   st.Workdir,
			Status:    assignment.StatusCreated,
			CreatedAt: time.Now().Format(time.RFC3339),
		}
		if err := st.Save(asg); err != nil {
			return errMsg2{err.Error()}
		}
		conn, err := client.New()
		if err != nil {
			return errMsg2{err.Error()}
		}
		defer conn.Close()
		if _, err := conn.Create(asg.ID, ag.LaunchCommand(), st.Workdir); err != nil {
			asg.Status = "failed"
			_ = st.Save(asg)
			return errMsg2{"start failed: " + err.Error()}
		}
		if id, err := ag.DiscoverNew(st.Workdir, marker, 15*time.Second); err == nil {
			asg.AgentSessionID = id
			asg.Status = assignment.StatusRunning
			_ = st.Save(asg)
		}
		return createdMsg{name: asg.Name}
	}
}

func (d *Dashboard) Update(msg tea.Msg) (tea.Model, tea.Cmd) {
	switch msg := msg.(type) {
	case tea.WindowSizeMsg:
		d.width, d.height = msg.Width, msg.Height
		return d, nil

	case tickMsg2:
		if d.view == dashList {
			return d, tea.Batch(d.refreshCmd(), dashTick())
		}
		return d, nil

	case dashDataMsg:
		if msg.err != nil {
			d.errMsg = msg.err.Error()
			return d, nil
		}
		d.entries = msg.entries
		d.indexEntries = msg.index
		d.daemon = msg.daemon
		d.clampCursor()
		return d, nil

	case errMsg2:
		d.errMsg = errStyle.Render(msg.msg)
		return d, nil

	case spawnedMsg:
		d.spawning = ""
		d.statusMsg = "opened " + msg.name + " in new terminal window"
		return d, d.refreshCmd()

	case createdMsg:
		d.statusMsg = "created " + msg.name
		return d, tea.Batch(d.refreshCmd(), openAssignmentCmd(d.workdir, msg.name))

	case inlineAttachMsg:
		return d, InlineAttachCmd(msg.workdir, msg.name)

	case attachDoneMsg:
		if msg.err != nil {
			d.errMsg = errStyle.Render("attach: " + msg.err.Error())
		}
		return d, d.refreshCmd()

	case tea.KeyMsg:
		if msg.String() == "ctrl+c" {
			return d, tea.Quit
		}
		switch d.view {
		case dashList:
			return d.updateList(msg)
		case dashForm:
			return d.updateForm(msg)
		}
	}
	return d, nil
}

func (d *Dashboard) clampCursor() {
	n := d.visibleCount()
	if d.cursor >= n {
		d.cursor = n - 1
	}
	if d.cursor < 0 {
		d.cursor = 0
	}
}

func (d *Dashboard) visibleCount() int {
	if d.showAll {
		return len(d.indexEntries)
	}
	return len(d.entries)
}

func (d *Dashboard) updateList(msg tea.KeyMsg) (tea.Model, tea.Cmd) {
	if d.confirmDel {
		switch msg.String() {
		case "y":
			d.confirmDel = false
			name, workdir, ok := d.selected()
			if !ok {
				return d, nil
			}
			return d, deleteAssignmentCmd(workdir, name)
		case "n", "esc":
			d.confirmDel = false
			return d, nil
		default:
			d.confirmDel = false
		}
	}

	switch msg.String() {
	case "q", "esc":
		return d, tea.Quit
	case "up", "k":
		if d.cursor > 0 {
			d.cursor--
		}
	case "down", "j":
		if d.cursor < d.visibleCount()-1 {
			d.cursor++
		}
	case "a":
		d.showAll = !d.showAll
		d.cursor = 0
	case "r":
		return d, d.refreshCmd()
	case "n":
		d.form.name.SetValue("")
		d.form.agent = 0
		d.form.focus = 0
		d.form.name.Focus()
		d.view = dashForm
		d.errMsg = ""
		return d, textinput.Blink
	case "s":
		id, ok := d.selectedID()
		if ok {
			return d, stopAssignmentCmd(id)
		}
	case "d":
		if _, _, ok := d.selected(); ok {
			d.confirmDel = true
		}
	case "enter":
		name, workdir, ok := d.selected()
		if ok {
			d.spawning = name
			return d, openAssignmentCmd(workdir, name)
		}
	}
	return d, nil
}

type deletedMsg struct{ name string }

func deleteAssignmentCmd(workdir, nameOrID string) tea.Cmd {
	return func() tea.Msg {
		st, err := assignment.Open(workdir)
		if err != nil {
			return errMsg2{err.Error()}
		}
		asg, err := st.Get(nameOrID)
		if err != nil {
			return errMsg2{err.Error()}
		}
		if conn, err := client.New(); err == nil {
			_, _ = conn.Do(protocol.ActionDelete, map[string]any{"id": asg.ID})
			conn.Close()
		}
		if err := st.Delete(asg.ID); err != nil {
			return errMsg2{err.Error()}
		}
		return deletedMsg{name: asg.Name}
	}
}

func stopAssignmentCmd(nameOrID string) tea.Cmd {
	return func() tea.Msg {
		conn, err := client.New()
		if err != nil {
			return errMsg2{err.Error()}
		}
		defer conn.Close()
		if _, err := conn.Do(protocol.ActionStop, map[string]any{"id": nameOrID}); err != nil {
			return errMsg2{err.Error()}
		}
		infos, _ := conn.List()
		return dashDataMsg{daemon: statusMap(infos)}
	}
}

func statusMap(infos []protocol.SessionInfo) map[string]string {
	m := map[string]string{}
	for _, in := range infos {
		m[in.Name] = in.Status
	}
	return m
}

func (d *Dashboard) selectedID() (string, bool) {
	if d.showAll {
		if d.cursor < len(d.indexEntries) {
			return d.indexEntries[d.cursor].ID, true
		}
		return "", false
	}
	if d.cursor < len(d.entries) {
		return d.entries[d.cursor].ID, true
	}
	return "", false
}

func (d *Dashboard) selected() (name, workdir string, ok bool) {
	if d.showAll {
		if d.cursor < len(d.indexEntries) {
			e := d.indexEntries[d.cursor]
			return e.Name, e.Workdir, true
		}
		return "", "", false
	}
	if d.cursor < len(d.entries) {
		e := d.entries[d.cursor]
		return e.Name, e.Workdir, true
	}
	return "", "", false
}

func (d *Dashboard) updateForm(msg tea.KeyMsg) (tea.Model, tea.Cmd) {
	switch msg.String() {
	case "esc":
		d.view = dashList
		return d, nil
	case "tab":
		if d.form.focus == 0 {
			d.form.focus = 1
			d.form.name.Blur()
		} else {
			d.form.focus = 0
			d.form.name.Focus()
		}
		return d, textinput.Blink
	case "left", "right":
		if d.form.focus == 1 {
			d.form.agent = (d.form.agent + 1) % 2
		}
		return d, nil
	case "enter":
		if d.form.focus == 1 {
			d.form.agent = (d.form.agent + 1) % 2
			return d, nil
		}
		name := strings.TrimSpace(d.form.name.Value())
		agentStr := "claude"
		if d.form.agent == 1 {
			agentStr = "opencode"
		}
		return d, createAssignmentCmd(d.workdir, name, agentStr)
	}
	var cmd tea.Cmd
	m, cmd := d.form.name.Update(msg)
	d.form.name = m
	return d, cmd
}

func (d *Dashboard) View() string {
	w := d.width
	if w <= 0 {
		w = 80
	}
	if d.view == dashForm {
		return d.formView()
	}
	return d.listView(w)
}

func (d *Dashboard) agentLabel() string {
	if d.form.agent == 0 {
		return "claude"
	}
	return "opencode"
}

func (d *Dashboard) formView() string {
	var b strings.Builder
	b.WriteString(titleStyle.Render(" protoagent ") + helpStyle.Render("  new assignment") + "\n\n")
	b.WriteString("  " + d.form.name.View() + "\n")
	var agentDisp string
	if d.form.focus == 1 {
		agentDisp = selStyle.Render("‹ " + d.agentLabel() + " ›")
	} else {
		agentDisp = helpStyle.Render("‹ " + d.agentLabel() + " ›")
	}
	b.WriteString("  agent > " + agentDisp + "\n")
	b.WriteString("\n" + helpStyle.Render("  tab field · ←→ switch agent · enter create · esc cancel"))
	if d.errMsg != "" {
		b.WriteString("\n" + d.errMsg)
	}
	return b.String()
}

func (d *Dashboard) listView(width int) string {
	var b strings.Builder
	b.WriteString(titleStyle.Render(" protoagent ") + helpStyle.Render("  dashboard — "+d.workdir) + "\n")
	scope := fmt.Sprintf("folder (%d)", len(d.entries))
	if d.showAll {
		scope = fmt.Sprintf("all folders (%d)", len(d.indexEntries))
	}
	b.WriteString(headerStyle.Render(" "+scope) + "\n\n")

	type row struct {
		status   string
		name     string
		agent    string
		sid      string
		folder   string
		selected bool
	}
	var rows []row
	if d.showAll {
		for i, e := range d.indexEntries {
			rows = append(rows, row{
				status: e.Status, name: e.Name, agent: e.Agent,
				sid: e.AgentSessionID, folder: e.Workdir, selected: i == d.cursor,
			})
		}
	} else {
		for i, e := range d.entries {
			status := e.Status
			if s, ok := d.daemon[e.ID]; ok {
				status = s
			}
			rows = append(rows, row{
				status: status, name: e.Name, agent: e.Agent,
				sid: e.AgentSessionID, selected: i == d.cursor,
			})
		}
	}

	if len(rows) == 0 {
		b.WriteString(helpStyle.Render("  no assignments — press ") + selStyle.Render("n") + helpStyle.Render(" to create one") + "\n")
	}
	for _, r := range rows {
		prefix := "  "
		if r.selected {
			prefix = selStyle.Render("▸ ")
		}
		status := r.status
		switch r.status {
		case protocol.StatusRunning:
			status = runStyle.Render("● running")
		case protocol.StatusFailed:
			status = failStyle.Render("● failed")
		case "created", "idle":
			status = stopStyle.Render("○ " + r.status)
		}
		sid := r.sid
		if len(sid) > 14 {
			sid = sid[:14] + "…"
		}
		if sid == "" {
			sid = "-"
		}
		line := fmt.Sprintf("%s%s %s %s %s",
			prefix,
			padTo(r.name, 16),
			padTo(status, 14),
			padTo(r.agent, 9),
			padTo(sid, 16),
		)
		if d.showAll {
			line += padTo(r.folder, 30)
		}
		b.WriteString(line + "\n")
	}

	if d.confirmDel {
		b.WriteString("\n" + errStyle.Render("  delete this assignment? y/n"))
	}
	if d.spawning != "" {
		b.WriteString("\n" + helpStyle.Render("  opening "+d.spawning+"..."))
	}
	if d.statusMsg != "" {
		b.WriteString("\n" + helpStyle.Render("  "+d.statusMsg))
	}

	hint := "n new · enter open · s stop · d delete · a "
	if d.showAll {
		hint += "folder view"
	} else {
		hint += "all folders"
	}
	hint += " · r refresh · q quit"
	b.WriteString("\n" + helpStyle.Render("  "+hint))

	if d.errMsg != "" {
		b.WriteString("\n" + d.errMsg)
	}
	return b.String()
}

func InlineAttachCmd(workdir, name string) tea.Cmd {
	exe, err := os.Executable()
	if err != nil {
		return func() tea.Msg { return attachDoneMsg{err} }
	}
	cmd := exec.Command(exe, "attach", name, "--workdir", workdir)
	cmd.Dir = workdir
	cmd.Stdin = os.Stdin
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	return tea.ExecProcess(cmd, func(err error) tea.Msg { return attachDoneMsg{err} })
}
