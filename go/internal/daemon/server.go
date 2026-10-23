package daemon

import (
	"bufio"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"
	"time"

	"protoagent/internal/protocol"
	"protoagent/internal/session"
)

type Server struct {
	mgr      *session.Manager
	sockPath string
}

func logf(format string, args ...any) {
	f, err := os.OpenFile(filepath.Join(os.Getenv("SESSMGR_DIR"), "daemon.log"),
		os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	fmt.Fprintf(f, time.Now().Format("15:04:05.000")+" "+format+"\n", args...)
}

func Run(dir string) error {
	sockPath := dir + "/daemon.sock"
	_ = os.Remove(sockPath)
	logf("daemon %d starting, sock=%s", os.Getpid(), sockPath)

	mgr, err := session.NewManager(dir)
	if err != nil {
		return fmt.Errorf("init manager: %w", err)
	}

	ln, err := net.Listen("unix", sockPath)
	if err != nil {
		return fmt.Errorf("listen: %w", err)
	}
	defer ln.Close()

	_ = os.WriteFile(dir+"/daemon.pid", []byte(fmt.Sprintf("%d", os.Getpid())), 0o644)

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)
	go func() {
		sig := <-sigCh
		logf("daemon %d got signal %v, shutting down", os.Getpid(), sig)
		mgr.Shutdown()
		ln.Close()
		os.Exit(0)
	}()

	srv := &Server{mgr: mgr, sockPath: sockPath}
	for {
		conn, err := ln.Accept()
		if err != nil {
			logf("daemon %d accept error: %v", os.Getpid(), err)
			return err
		}
		logf("daemon %d conn from %v", os.Getpid(), conn.RemoteAddr())
		go srv.handle(conn)
	}
}

func (s *Server) handle(conn net.Conn) {
	defer conn.Close()
	w := json.NewEncoder(conn)
	r := bufio.NewScanner(conn)
	r.Buffer(make([]byte, 0, 256*1024), 16*1024*1024)

	for r.Scan() {
		var req protocol.Request
		if err := json.Unmarshal(r.Bytes(), &req); err != nil {
			_ = w.Encode(protocol.Response{OK: false, Error: "bad request"})
			continue
		}
		if req.Action == protocol.ActionAttach {
			if !s.attach(conn, w, req) {
				return
			}
			return
		}
		resp := s.dispatch(req)
		if err := w.Encode(resp); err != nil {
			return
		}
	}
}

func (s *Server) dispatch(req protocol.Request) protocol.Response {
	resp := protocol.Response{ID: req.ID}
	logf("dispatch %s id=%s params=%v", req.Action, req.ID, req.Params)
	switch req.Action {
	case protocol.ActionList:
		data, _ := json.Marshal(s.mgr.List())
		resp.OK = true
		resp.Data = data

	case protocol.ActionCreate:
		name, _ := req.Params["name"].(string)
		cmd, _ := req.Params["cmd"].(string)
		workdir, _ := req.Params["workdir"].(string)
		info, err := s.mgr.Create(name, cmd, workdir)
		if err != nil {
			resp.Error = err.Error()
			return resp
		}
		data, _ := json.Marshal(info)
		resp.OK = true
		resp.Data = data

	case protocol.ActionStop:
		key, _ := req.Params["id"].(string)
		if err := s.mgr.Stop(key); err != nil {
			resp.Error = err.Error()
			return resp
		}
		resp.OK = true

	case protocol.ActionRestart:
		key, _ := req.Params["id"].(string)
		if err := s.mgr.Restart(key); err != nil {
			resp.Error = err.Error()
			return resp
		}
		resp.OK = true

	case protocol.ActionDelete:
		key, _ := req.Params["id"].(string)
		if err := s.mgr.Delete(key); err != nil {
			resp.Error = err.Error()
			return resp
		}
		resp.OK = true

	default:
		resp.Error = "unknown action: " + req.Action
	}
	return resp
}

func (s *Server) attach(conn net.Conn, w *json.Encoder, req protocol.Request) bool {
	key, _ := req.Params["id"].(string)
	if _, err := s.mgr.GetByNameOrID(key); err != nil {
		_ = w.Encode(protocol.Response{ID: req.ID, Error: err.Error()})
		return true
	}

	const tailLimit = 512 * 1024
	const chunkSize = 32 * 1024
	tail, err := s.mgr.LogTail(key, tailLimit)
	if err == nil && len(tail) > 0 {
		for off := 0; off < len(tail); off += chunkSize {
			end := off + chunkSize
			if end > len(tail) {
				end = len(tail)
			}
			ev := protocol.Event{
				Type:      protocol.EventOutput,
				SessionID: key,
				Data:      base64.StdEncoding.EncodeToString(tail[off:end]),
			}
			if err := w.Encode(ev); err != nil {
				return false
			}
		}
	}
	if err := w.Encode(protocol.Event{Type: protocol.EventTailEnd, SessionID: key}); err != nil {
		return false
	}

	ch, cancel, err := s.mgr.Subscribe(key)
	if err != nil {
		_ = w.Encode(protocol.Response{ID: req.ID, Error: err.Error()})
		return true
	}
	defer cancel()

	_ = w.Encode(protocol.Response{ID: req.ID, OK: true})

	go s.attachInputLoop(conn, key)

	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for {
		select {
		case ev, ok := <-ch:
			if !ok {
				return true
			}
			if err := w.Encode(ev); err != nil {
				return false
			}
		case <-ticker.C:
			if err := w.Encode(protocol.Event{Type: protocol.EventPing}); err != nil {
				return false
			}
		}
	}
}

func (s *Server) attachInputLoop(conn net.Conn, key string) {
	r := bufio.NewScanner(conn)
	r.Buffer(make([]byte, 0, 256*1024), 16*1024*1024)
	for r.Scan() {
		var req protocol.Request
		if err := json.Unmarshal(r.Bytes(), &req); err != nil {
			continue
		}
		switch req.Action {
		case protocol.ActionInput:
			data, _ := req.Params["data"].(string)
			raw, err := base64.StdEncoding.DecodeString(data)
			if err != nil {
				continue
			}
			_ = s.mgr.Write(key, raw)
		case protocol.ActionResize:
			cols, _ := req.Params["cols"].(float64)
			rows, _ := req.Params["rows"].(float64)
			_ = s.mgr.Resize(key, int(cols), int(rows))
		}
	}
}
