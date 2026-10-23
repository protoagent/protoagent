package protocol

import "encoding/json"

const (
	ActionList    = "list"
	ActionCreate  = "create"
	ActionStop    = "stop"
	ActionRestart = "restart"
	ActionDelete  = "delete"
	ActionAttach  = "attach"
	ActionInput   = "input"
	ActionResize  = "resize"
)

type Request struct {
	ID     uint64         `json:"id"`
	Action string         `json:"action"`
	Params map[string]any `json:"params,omitempty"`
}

type Response struct {
	ID    uint64          `json:"id"`
	OK    bool            `json:"ok"`
	Error string          `json:"error,omitempty"`
	Data  json.RawMessage `json:"data,omitempty"`
}

type Event struct {
	Type      string `json:"type"`
	SessionID string `json:"session_id,omitempty"`
	Data      string `json:"data,omitempty"`
	Status    string `json:"status,omitempty"`
	ExitCode  int    `json:"exit_code,omitempty"`
}

const (
	EventOutput  = "output"
	EventStatus  = "status"
	EventEnd     = "end"
	EventPing    = "ping"
	EventTailEnd = "tail_end"
)

type SessionInfo struct {
	ID         string `json:"id"`
	Name       string `json:"name"`
	Cmd        string `json:"cmd"`
	Workdir    string `json:"workdir"`
	Status     string `json:"status"`
	ExitCode   int    `json:"exit_code"`
	PID        int    `json:"pid,omitempty"`
	StartedAt  string `json:"started_at,omitempty"`
	FinishedAt string `json:"finished_at,omitempty"`
}

const (
	StatusRunning    = "running"
	StatusStopped    = "stopped"
	StatusFailed     = "failed"
	StatusRestarting = "restarting"
)
