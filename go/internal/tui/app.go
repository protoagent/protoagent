package tui

import (
	"encoding/base64"
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/charmbracelet/bubbles/textinput"
	"github.com/charmbracelet/bubbles/viewport"
	tea "github.com/charmbracelet/bubbletea"
	"github.com/charmbracelet/lipgloss"

	"protoagent/internal/client"
	"protoagent/internal/protocol"
)

var (
	titleStyle   = lipgloss.NewStyle().Bold(true).Foreground(lipgloss.Color("205"))
	headerStyle  = lipgloss.NewStyle().Foreground(lipgloss.Color("240"))
	selStyle     = lipgloss.NewStyle().Bold(true).Foreground(lipgloss.Color("205"))
	runStyle     = lipgloss.NewStyle().Foreground(lipgloss.Color("42"))
	failStyle    = lipgloss.NewStyle().Foreground(lipgloss.Color("196"))
	stopStyle    = lipgloss.NewStyle().Foreground(lipgloss.Color("244"))
	restartStyle = lipgloss.NewStyle().Foreground(lipgloss.Color("39"))
	errStyle     = lipgloss.NewStyle().Foreground(lipgloss.Color("196"))
	helpStyle    = lipgloss.NewStyle().Foreground(lipgloss.Color("240"))
	viewTitleSty = lipgloss.NewStyle().Bold(true).Background(lipgloss.Color("236"))
)

type view int

const (
	viewList view = iota
	viewForm
	viewViewer
)

type tickMsg time.Time

type Model struct {
	view   view
	width  int
	height int
	errMsg string

	list   *ListModel
	form   *FormModel
	viewer *ViewerModel
}

func New() (*Model, error) {
	return &Model{
		view: viewList,
		list: NewListModel(),
		form: NewFormModel(),
	}, nil
}

func (m *Model) Init() tea.Cmd {
	return tea.Batch(tick(), m.list.refresh())
}

func tick() tea.Cmd {
	return tea.Tick(2*time.Second, func(t time.Time) tea.Msg { return tickMsg(t) })
}

func (m *Model) Update(msg tea.Msg) (tea.Model, tea.Cmd) {
	switch msg := msg.(type) {
	case tea.WindowSizeMsg:
		m.width, m.height = msg.Width, msg.Height
		return m, nil

	case tickMsg:
		var cmd tea.Cmd
		if m.view == viewList || m.view == viewViewer {
			cmd = m.list.refresh()
		}
		return m, tea.Batch(cmd, tick())

	case tea.KeyMsg:
		if msg.String() == "ctrl+c" {
			return m, tea.Quit
		}
		switch m.view {
		case viewList:
			return m.updateList(msg)
		case viewForm:
			return m.updateForm(msg)
		case viewViewer:
			return m.updateViewer(msg)
		}
		return m, nil

	case listMsg:
		return m, m.list.update(msg)
	case errMsg:
		m.errMsg = msg.msg
		return m, nil
	case formDoneMsg:
		m.form.busy = false
		if msg.err != nil {
			m.errMsg = errStyle.Render("create failed: " + msg.err.Error())
			return m, nil
		}
		m.view = viewList
		return m, m.list.refresh()
	case outputMsg, streamClosedMsg:
		if m.viewer != nil {
			return m, m.viewer.update(msg)
		}
		return m, nil
	}
	return m, nil
}

func (m *Model) updateList(msg tea.KeyMsg) (tea.Model, tea.Cmd) {
	l := m.list
	if l.confirmDelete {
		switch msg.String() {
		case "y":
			info, ok := l.selected()
			l.confirmDelete = false
			if !ok {
				return m, nil
			}
			m.errMsg = ""
			return m, l.action(func(conn *client.Conn) error {
				_, err := conn.Do(protocol.ActionDelete, map[string]any{"id": info.ID})
				return err
			})
		case "n", "esc":
			l.confirmDelete = false
			return m, nil
		default:
			l.confirmDelete = false
		}
	}

	switch msg.String() {
	case "q", "esc":
		return m, tea.Quit
	case "n":
		m.form.reset()
		m.view = viewForm
		m.errMsg = ""
		return m, m.form.focusFirst()
	case "s":
		if info, ok := l.selected(); ok {
			m.errMsg = ""
			return m, l.action(func(conn *client.Conn) error {
				_, err := conn.Do(protocol.ActionStop, map[string]any{"id": info.ID})
				return err
			})
		}
	case "r":
		if info, ok := l.selected(); ok {
			m.errMsg = ""
			return m, l.action(func(conn *client.Conn) error {
				_, err := conn.Do(protocol.ActionRestart, map[string]any{"id": info.ID})
				return err
			})
		}
	case "d":
		if _, ok := l.selected(); ok {
			l.confirmDelete = true
		}
	case "enter", "a":
		if info, ok := l.selected(); ok {
			conn, err := client.New()
			if err != nil {
				m.errMsg = err.Error()
				return m, nil
			}
			v := NewViewerModel(conn, info)
			m.viewer = v
			m.view = viewViewer
			m.errMsg = ""
			return m, v.start()
		}
	}
	return m, l.update(msg)
}

func (m *Model) updateForm(msg tea.KeyMsg) (tea.Model, tea.Cmd) {
	switch msg.String() {
	case "esc":
		m.view = viewList
		return m, nil
	}
	return m, m.form.update(msg)
}

func (m *Model) updateViewer(msg tea.KeyMsg) (tea.Model, tea.Cmd) {
	switch msg.String() {
	case "esc", "q":
		m.viewer.close()
		m.viewer = nil
		m.view = viewList
		return m, nil
	}
	return m, m.viewer.update(msg)
}

func (m *Model) View() string {
	w, h := m.width, m.height
	if w <= 0 {
		w = 80
	}
	if h <= 0 {
		h = 24
	}
	var b strings.Builder
	switch m.view {
	case viewList:
		b.WriteString(m.list.view(w))
	case viewForm:
		b.WriteString(m.form.view(w))
	case viewViewer:
		b.WriteString(m.viewer.view(w, h))
	}
	if m.errMsg != "" {
		b.WriteString("\n" + m.errMsg)
	}
	return b.String()
}

type ListModel struct {
	infos         []protocol.SessionInfo
	cursor        int
	confirmDelete bool
}

func NewListModel() *ListModel {
	return &ListModel{}
}

type listMsg struct {
	infos []protocol.SessionInfo
	err   error
}

type errMsg struct{ msg string }

func (l *ListModel) refresh() tea.Cmd {
	return func() tea.Msg {
		conn, err := client.New()
		if err != nil {
			return listMsg{err: err}
		}
		defer conn.Close()
		infos, err := conn.List()
		return listMsg{infos: infos, err: err}
	}
}

func (l *ListModel) action(fn func(conn *client.Conn) error) tea.Cmd {
	return func() tea.Msg {
		conn, err := client.New()
		if err != nil {
			return errMsg{err.Error()}
		}
		defer conn.Close()
		if err := fn(conn); err != nil {
			return errMsg{err.Error()}
		}
		infos, _ := conn.List()
		return listMsg{infos: infos}
	}
}

func (l *ListModel) update(msg tea.Msg) tea.Cmd {
	switch msg := msg.(type) {
	case tea.KeyMsg:
		switch msg.String() {
		case "up", "k":
			if l.cursor > 0 {
				l.cursor--
			}
		case "down", "j":
			if l.cursor < len(l.infos)-1 {
				l.cursor++
			}
		}
		return nil
	case listMsg:
		if msg.err != nil {
			return nil
		}
		l.infos = msg.infos
		if l.cursor >= len(l.infos) {
			l.cursor = max(0, len(l.infos)-1)
		}
	}
	return nil
}

func (l *ListModel) selected() (protocol.SessionInfo, bool) {
	if len(l.infos) == 0 || l.cursor >= len(l.infos) {
		return protocol.SessionInfo{}, false
	}
	return l.infos[l.cursor], true
}

func statusRender(s string) string {
	switch s {
	case protocol.StatusRunning:
		return runStyle.Render("● running")
	case protocol.StatusFailed:
		return failStyle.Render("● failed")
	case protocol.StatusRestarting:
		return restartStyle.Render("● restarting")
	default:
		return stopStyle.Render("○ stopped")
	}
}

func padTo(s string, w int) string {
	d := w - lipgloss.Width(s)
	if d <= 0 {
		return s
	}
	return s + strings.Repeat(" ", d)
}

func uptimeOf(info protocol.SessionInfo) string {
	if info.Status != protocol.StatusRunning || info.StartedAt == "" {
		return "-"
	}
	t, err := time.Parse(time.RFC3339, info.StartedAt)
	if err != nil {
		return "-"
	}
	return time.Since(t).Round(time.Second).String()
}

func (l *ListModel) view(width int) string {
	var b strings.Builder
	b.WriteString(titleStyle.Render(" protoagent ") + helpStyle.Render("  session manager") + "\n")
	b.WriteString(headerStyle.Render(fmt.Sprintf(" %d session(s)", len(l.infos))) + "\n\n")

	if len(l.infos) == 0 {
		b.WriteString(helpStyle.Render("  no sessions yet — press ") + selStyle.Render("n") + helpStyle.Render(" to create one") + "\n")
	}

	const nameW, upW = 18, 10
	for i, info := range l.infos {
		sel := "  "
		if i == l.cursor {
			sel = selStyle.Render("▸ ")
		}
		name := info.Name
		if lipgloss.Width(name) > nameW {
			name = name[:max(1, nameW-3)] + "…"
		}
		line := fmt.Sprintf("%s%s %s %s %s",
			sel,
			padTo(name, nameW),
			padTo(statusRender(info.Status), 14),
			padTo(uptimeOf(info), upW),
			info.Cmd)
		b.WriteString(line + "\n")
	}

	if l.confirmDelete {
		b.WriteString("\n" + errStyle.Render("  delete this session? y/n"))
	}

	b.WriteString("\n" + helpStyle.Render("  n new · s stop · r restart · d delete · enter attach · q quit"))
	return b.String()
}

type FormModel struct {
	inputs []textinput.Model
	focus  int
	busy   bool
}

func NewFormModel() *FormModel {
	name := textinput.New()
	name.Placeholder = "my-session"
	name.CharLimit = 64
	name.Prompt = "name > "

	cmd := textinput.New()
	cmd.Placeholder = "claude"
	cmd.CharLimit = 512
	cmd.Prompt = "cmd  > "
	cmd.SetValue("claude")

	wd := textinput.New()
	wd.Placeholder = "/path/to/workdir"
	wd.CharLimit = 512
	wd.Prompt = "dir  > "
	wd.SetValue(mustWorkdir())

	return &FormModel{inputs: []textinput.Model{name, cmd, wd}}
}

func mustWorkdir() string {
	wd, err := os.Getwd()
	if err != nil {
		return ""
	}
	return wd
}

func (f *FormModel) reset() {
	f.inputs[0].SetValue("")
	f.inputs[1].SetValue("claude")
	f.inputs[2].SetValue(mustWorkdir())
	f.focus = 0
	f.busy = false
}

func (f *FormModel) focusFirst() tea.Cmd {
	for i := range f.inputs {
		f.inputs[i].Blur()
	}
	f.inputs[0].Focus()
	return textinput.Blink
}

func (f *FormModel) update(msg tea.Msg) tea.Cmd {
	if key, ok := msg.(tea.KeyMsg); ok && !f.busy {
		switch key.String() {
		case "tab":
			f.inputs[f.focus].Blur()
			f.focus = (f.focus + 1) % len(f.inputs)
			f.inputs[f.focus].Focus()
			return textinput.Blink
		case "shift+tab":
			f.inputs[f.focus].Blur()
			f.focus = (f.focus - 1 + len(f.inputs)) % len(f.inputs)
			f.inputs[f.focus].Focus()
			return textinput.Blink
		case "enter":
			if strings.TrimSpace(f.inputs[0].Value()) == "" {
				return nil
			}
			f.busy = true
			name := strings.TrimSpace(f.inputs[0].Value())
			cmdStr := strings.TrimSpace(f.inputs[1].Value())
			wd := strings.TrimSpace(f.inputs[2].Value())
			return func() tea.Msg {
				conn, err := client.New()
				if err != nil {
					return formDoneMsg{err: err}
				}
				defer conn.Close()
				_, err = conn.Create(name, cmdStr, wd)
				return formDoneMsg{err: err}
			}
		}
	}
	var cmds []tea.Cmd
	for i := range f.inputs {
		var c tea.Cmd
		var m textinput.Model
		m, c = f.inputs[i].Update(msg)
		f.inputs[i] = m
		cmds = append(cmds, c)
	}
	return tea.Batch(cmds...)
}

type formDoneMsg struct{ err error }

func (f *FormModel) view(width int) string {
	var b strings.Builder
	b.WriteString(titleStyle.Render(" new session ") + "\n\n")
	for _, in := range f.inputs {
		b.WriteString("  " + in.View() + "\n\n")
	}
	if f.busy {
		b.WriteString(helpStyle.Render("  creating..."))
	}
	b.WriteString("\n" + helpStyle.Render("  tab next field · enter create · esc cancel"))
	return b.String()
}

type ViewerModel struct {
	session protocol.SessionInfo
	conn    *client.Conn
	stream  *client.AttachStream
	outCh   chan []byte
	vp      viewport.Model
	content strings.Builder
	follow  bool
}

func NewViewerModel(conn *client.Conn, info protocol.SessionInfo) *ViewerModel {
	vp := viewport.New(80, 20)
	return &ViewerModel{
		session: info,
		conn:    conn,
		outCh:   make(chan []byte, 512),
		vp:      vp,
		follow:  true,
	}
}

func (v *ViewerModel) start() tea.Cmd {
	st, err := v.conn.Attach(v.session.ID)
	if err != nil {
		v.content.WriteString("\r\n[attach error] " + err.Error() + "\r\n")
		v.vp.SetContent(v.content.String())
		return nil
	}
	v.stream = st
	go func() {
		for ev := range st.Ch {
			if ev.Type == protocol.EventOutput && ev.Data != "" {
				if data, err := base64.StdEncoding.DecodeString(ev.Data); err == nil {
					select {
					case v.outCh <- data:
					default:
					}
				}
			}
		}
	}()
	return waitForOutput(v.outCh)
}

func waitForOutput(ch chan []byte) tea.Cmd {
	return func() tea.Msg {
		data, ok := <-ch
		if !ok {
			return streamClosedMsg{}
		}
		return outputMsg(data)
	}
}

type outputMsg []byte
type streamClosedMsg struct{}

func (v *ViewerModel) update(msg tea.Msg) tea.Cmd {
	switch msg := msg.(type) {
	case outputMsg:
		v.content.Write(msg)
		wasBottom := v.vp.AtBottom() || v.follow
		v.vp.SetContent(v.content.String())
		if wasBottom && v.follow {
			v.vp.GotoBottom()
		}
		return waitForOutput(v.outCh)
	case streamClosedMsg:
		return nil
	case tea.KeyMsg:
		switch msg.String() {
		case "up", "k":
			v.follow = false
			v.vp.LineUp(1)
		case "down", "j":
			v.vp.LineDown(1)
			if v.vp.AtBottom() {
				v.follow = true
			}
		case "pgup":
			v.follow = false
			v.vp.HalfPageUp()
		case "pgdown", "space":
			v.vp.HalfPageDown()
			if v.vp.AtBottom() {
				v.follow = true
			}
		case "g", "home":
			v.follow = false
			v.vp.GotoTop()
		case "G", "end":
			v.follow = true
			v.vp.GotoBottom()
		}
	}
	return nil
}

func (v *ViewerModel) close() {
	if v.stream != nil {
		v.stream.Close()
	}
}

func (v *ViewerModel) view(width, height int) string {
	headerH, footerH := 2, 1
	v.vp.Width = width
	v.vp.Height = max(1, height-headerH-footerH)

	title := viewTitleSty.Render(" "+v.session.Name+" ") +
		" " + statusRender(v.session.Status) +
		helpStyle.Render("  "+v.session.Cmd+" @ "+v.session.Workdir)
	footer := helpStyle.Render("  ↑↓ scroll · G bottom/follow · esc back")
	return title + "\n" + v.vp.View() + "\n" + footer
}
