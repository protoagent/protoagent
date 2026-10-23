package attach

import (
	"encoding/base64"
	"errors"
	"os"
	"os/signal"
	"syscall"

	"golang.org/x/term"

	"protoagent/internal/client"
	"protoagent/internal/protocol"
)

const detachByte = 0x1d

var ErrDetached = errors.New("detached")

func Interactive(st *client.AttachStream) error {
	fd := int(os.Stdin.Fd())
	oldState, err := term.MakeRaw(fd)
	if err != nil {
		return err
	}
	defer term.Restore(fd, oldState)

	if cols, rows, err := term.GetSize(fd); err == nil {
		_ = st.SendResize(cols, rows)
	}

	winch := make(chan os.Signal, 1)
	signal.Notify(winch, syscall.SIGWINCH)
	defer signal.Stop(winch)

	errCh := make(chan error, 4)

	go func() {
		buf := make([]byte, 4096)
		for {
			n, err := os.Stdin.Read(buf)
			if n > 0 {
				chunk := buf[:n]
				detach := false
				for _, b := range chunk {
					if b == detachByte {
						detach = true
						break
					}
				}
				if detach {
					errCh <- ErrDetached
					return
				}
				if err := st.SendInput(chunk); err != nil {
					errCh <- err
					return
				}
			}
			if err != nil {
				errCh <- err
				return
			}
		}
	}()

	go func() {
		for {
			select {
			case <-winch:
			default:
			}
			if cols, rows, err := term.GetSize(fd); err == nil {
				if err := st.SendResize(cols, rows); err != nil {
					errCh <- err
					return
				}
			}
			<-winch
		}
	}()

	for {
		select {
		case err := <-errCh:
			return err
		case ev, ok := <-st.Ch:
			if !ok {
				return nil
			}
			switch ev.Type {
			case protocol.EventOutput:
				data, err := base64.StdEncoding.DecodeString(ev.Data)
				if err == nil && len(data) > 0 {
					if _, err := os.Stdout.Write(data); err != nil {
						return err
					}
				}
			case protocol.EventStatus:
				return nil
			}
		}
	}
}
