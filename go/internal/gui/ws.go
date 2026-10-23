package gui

import (
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"time"

	"github.com/gorilla/websocket"

	"protoagent/internal/assignment"
	"protoagent/internal/client"
	"protoagent/internal/core"
	"protoagent/internal/project"
	"protoagent/internal/protocol"
)

var upgrader = websocket.Upgrader{
	ReadBufferSize:  32 * 1024,
	WriteBufferSize: 32 * 1024,
	CheckOrigin:     func(r *http.Request) bool { return true },
}

func wslog(format string, args ...any) {
	fmt.Fprintf(os.Stderr, time.Now().Format("15:04:05.000")+" ws: "+format+"\n", args...)
}

func (s *Server) handleWS(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	wslog("conn request name=%q", q.Get("name"))
	abs, err := project.ValidateWorkdir(q.Get("path"))
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	st, err := assignment.Open(abs)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	asg, err := st.Get(q.Get("name"))
	if err != nil {
		http.Error(w, err.Error(), http.StatusNotFound)
		return
	}
	wslog("ensure running %s", asg.ID)
	if _, err := core.EnsureRunning(abs, q.Get("name")); err != nil {
		wslog("ensure failed: %v", err)
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	wslog("upgrading")
	ws, err := upgrader.Upgrade(w, r, nil)
	if err != nil {
		wslog("upgrade failed: %v", err)
		return
	}
	defer ws.Close()
	wslog("upgraded, attaching")

	conn, err := client.NewSized()
	if err != nil {
		ws.WriteMessage(websocket.TextMessage, []byte(`{"type":"error","message":"daemon unavailable"}`))
		return
	}
	defer conn.Close()

	stream, err := conn.Attach(asg.ID)
	if err != nil {
		wslog("attach failed: %v", err)
		msg, _ := json.Marshal(map[string]string{"type": "error", "message": err.Error()})
		ws.WriteMessage(websocket.TextMessage, msg)
		return
	}
	wslog("attached, streaming")

	done := make(chan struct{})
	go func() {
		defer close(done)
		for {
			mt, data, err := ws.ReadMessage()
			if err != nil {
				return
			}
			if mt == websocket.BinaryMessage {
				_ = stream.SendInput(data)
				continue
			}
			var m struct {
				Type string `json:"type"`
				Cols int    `json:"cols"`
				Rows int    `json:"rows"`
			}
			if json.Unmarshal(data, &m) == nil && m.Type == "resize" && m.Cols > 0 && m.Rows > 0 {
				_ = stream.SendResize(m.Cols, m.Rows)
			}
		}
	}()

	defer func() {
		stream.Close()
		<-done
	}()

	for ev := range stream.Ch {
		switch ev.Type {
		case protocol.EventOutput:
			raw, err := base64.StdEncoding.DecodeString(ev.Data)
			if err != nil || len(raw) == 0 {
				continue
			}
			if err := ws.WriteMessage(websocket.BinaryMessage, raw); err != nil {
				return
			}
		case protocol.EventTailEnd:
			if err := ws.WriteMessage(websocket.TextMessage, []byte(`{"type":"tail_end"}`)); err != nil {
				return
			}
		case protocol.EventStatus:
			msg, _ := json.Marshal(map[string]any{
				"type":   "status",
				"status": ev.Status,
				"code":   ev.ExitCode,
			})
			_ = ws.WriteMessage(websocket.TextMessage, msg)
			return
		}
	}
	msg, _ := json.Marshal(map[string]string{"type": "status", "status": "detached"})
	_ = ws.WriteMessage(websocket.TextMessage, msg)
}
