package client

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"syscall"
	"time"

	"encoding/base64"

	"protoagent/internal/protocol"
)

func Dir() string {
	if v := os.Getenv("SESSMGR_DIR"); v != "" {
		return v
	}
	home, _ := os.UserHomeDir()
	return filepath.Join(home, ".sessmgr")
}

func SockPath() string {
	return filepath.Join(Dir(), "daemon.sock")
}

func Dial() (net.Conn, error) {
	return net.DialTimeout("unix", SockPath(), 2*time.Second)
}

func EnsureDaemon() error {
	if c, err := Dial(); err == nil {
		c.Close()
		return nil
	}
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	_ = os.MkdirAll(Dir(), 0o755)
	cmd := exec.Command(exe, "daemon")
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	cmd.Stdin = nil
	cmd.Stdout = nil
	cmd.Stderr = nil
	if err := cmd.Start(); err != nil {
		return err
	}
	go cmd.Wait()
	for i := 0; i < 40; i++ {
		c, err := Dial()
		if err == nil {
			c.Close()
			return nil
		}
		time.Sleep(100 * time.Millisecond)
	}
	return fmt.Errorf("daemon did not start")
}

type Conn struct {
	conn net.Conn
	r    *bufio.Scanner
	w    *json.Encoder
	next uint64
}

func New() (*Conn, error) {
	if err := EnsureDaemon(); err != nil {
		return nil, err
	}
	c, err := Dial()
	if err != nil {
		return nil, err
	}
	return &Conn{
		conn: c,
		r:    bufio.NewScanner(c),
		w:    json.NewEncoder(c),
	}, nil
}

func NewSized() (*Conn, error) {
	if err := EnsureDaemon(); err != nil {
		return nil, err
	}
	c, err := Dial()
	if err != nil {
		return nil, err
	}
	sc := bufio.NewScanner(c)
	sc.Buffer(make([]byte, 0, 256*1024), 16*1024*1024)
	return &Conn{
		conn: c,
		r:    sc,
		w:    json.NewEncoder(c),
	}, nil
}

func (c *Conn) Close() { c.conn.Close() }

func (c *Conn) Do(action string, params map[string]any) (protocol.Response, error) {
	c.next++
	req := protocol.Request{ID: c.next, Action: action, Params: params}
	if err := c.w.Encode(req); err != nil {
		return protocol.Response{}, err
	}
	if !c.r.Scan() {
		return protocol.Response{}, fmt.Errorf("daemon connection closed")
	}
	var resp protocol.Response
	if err := json.Unmarshal(c.r.Bytes(), &resp); err != nil {
		return protocol.Response{}, err
	}
	if !resp.OK {
		return resp, fmt.Errorf("%s", resp.Error)
	}
	return resp, nil
}

func (c *Conn) List() ([]protocol.SessionInfo, error) {
	resp, err := c.Do(protocol.ActionList, nil)
	if err != nil {
		return nil, err
	}
	var infos []protocol.SessionInfo
	if err := json.Unmarshal(resp.Data, &infos); err != nil {
		return nil, err
	}
	return infos, nil
}

func (c *Conn) Create(name, cmd, workdir string) (protocol.SessionInfo, error) {
	resp, err := c.Do(protocol.ActionCreate, map[string]any{
		"name": name, "cmd": cmd, "workdir": workdir,
	})
	if err != nil {
		return protocol.SessionInfo{}, err
	}
	var info protocol.SessionInfo
	err = json.Unmarshal(resp.Data, &info)
	return info, err
}

type AttachStream struct {
	Conn *Conn
	Ch   chan protocol.Event
	err  error
	mu   sync.Mutex
}

func (s *AttachStream) sendRequest(req protocol.Request) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.Conn.w.Encode(req)
}

func (s *AttachStream) SendInput(data []byte) error {
	return s.sendRequest(protocol.Request{
		Action: protocol.ActionInput,
		Params: map[string]any{"data": base64.StdEncoding.EncodeToString(data)},
	})
}

func (s *AttachStream) SendResize(cols, rows int) error {
	return s.sendRequest(protocol.Request{
		Action: protocol.ActionResize,
		Params: map[string]any{"cols": cols, "rows": rows},
	})
}

func (c *Conn) Attach(key string) (*AttachStream, error) {
	st := &AttachStream{Conn: c, Ch: make(chan protocol.Event, 512)}
	c.next++
	req := protocol.Request{ID: c.next, Action: protocol.ActionAttach, Params: map[string]any{"id": key}}
	if err := c.w.Encode(req); err != nil {
		return nil, err
	}
	gotResponse := false
	for c.r.Scan() {
		var ev protocol.Event
		if json.Unmarshal(c.r.Bytes(), &ev) == nil && ev.Type != "" {
			st.Ch <- ev
			continue
		}
		var resp protocol.Response
		if err := json.Unmarshal(c.r.Bytes(), &resp); err != nil {
			return nil, err
		}
		if !resp.OK {
			return nil, fmt.Errorf("%s", resp.Error)
		}
		gotResponse = true
		break
	}
	if !gotResponse {
		return nil, fmt.Errorf("daemon closed connection during attach")
	}

	go func() {
		defer close(st.Ch)
		for c.r.Scan() {
			var ev protocol.Event
			if err := json.Unmarshal(c.r.Bytes(), &ev); err != nil {
				st.err = err
				return
			}
			if ev.Type == protocol.EventPing {
				continue
			}
			select {
			case st.Ch <- ev:
			default:
			}
		}
	}()
	return st, nil
}

func (s *AttachStream) Close() { s.Conn.Close() }
