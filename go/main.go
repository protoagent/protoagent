package main

import (
	"encoding/base64"
	"flag"
	"fmt"
	"os"
	"text/tabwriter"
	"time"

	tea "github.com/charmbracelet/bubbletea"

	"protoagent/internal/cli"
	"protoagent/internal/client"
	"protoagent/internal/daemon"
	"protoagent/internal/gui"
	"protoagent/internal/project"
	"protoagent/internal/protocol"
	"protoagent/internal/tui"
)

func main() {
	if err := os.MkdirAll(client.Dir(), 0o755); err != nil {
		fatal(err)
	}

	args := os.Args[1:]
	if len(args) > 0 && args[0] == "daemon" {
		if err := daemon.Run(client.Dir()); err != nil {
			fatal(err)
		}
		return
	}
	if len(args) > 0 {
		switch args[0] {
		case "new", "open", "ls", "rm", "set-id", "id", "sync", "attach":
			cli.Dispatch(args[0], args[1:])
			return
		case "ctl":
			runCtl(args[1:])
			return
		case "tui":
			runGlobalTUI()
			return
		case "gui":
			if err := gui.Run(); err != nil {
				fatal(err)
			}
			return
		case "init":
			runInit(args[1:])
			return
		}
	}

	if !isTTY(os.Stdin) {
		if err := gui.Run(); err != nil {
			runDashboard()
		}
		return
	}
	runDashboard()
}

func isTTY(f *os.File) bool {
	st, err := f.Stat()
	if err != nil {
		return false
	}
	return st.Mode()&os.ModeCharDevice != 0
}

func runInit(args []string) {
	fs := flag.NewFlagSet("init", flag.ExitOnError)
	name := fs.String("n", "", "project name")
	desc := fs.String("d", "", "project description")
	_ = fs.Parse(args)
	wd, err := os.Getwd()
	if err != nil {
		fatal(err)
	}
	info, err := project.Init(wd, *name, *desc)
	if err != nil {
		fatal(err)
	}
	fmt.Printf("initialized protoagent project %q in %s\n", info.Name, wd)
}

func runDashboard() {
	d, err := tui.NewDashboard()
	if err != nil {
		fatal(err)
	}
	p := tea.NewProgram(d, tea.WithAltScreen())
	if _, err := p.Run(); err != nil {
		fatal(err)
	}
}

func runGlobalTUI() {
	m, err := tui.New()
	if err != nil {
		fatal(err)
	}
	p := tea.NewProgram(m, tea.WithAltScreen())
	if _, err := p.Run(); err != nil {
		fatal(err)
	}
}

func fatal(err error) {
	fmt.Fprintln(os.Stderr, "error:", err)
	os.Exit(1)
}

func runCtl(args []string) {
	if len(args) == 0 {
		fmt.Fprintln(os.Stderr, "usage: protoagent ctl <list|create|stop|restart|delete|log|attach> [args]")
		os.Exit(2)
	}

	conn, err := client.New()
	if err != nil {
		fatal(err)
	}
	defer conn.Close()

	switch args[0] {
	case "list":
		infos, err := conn.List()
		if err != nil {
			fatal(err)
		}
		w := tabwriter.NewWriter(os.Stdout, 2, 4, 2, ' ', 0)
		fmt.Fprintln(w, "ID\tNAME\tSTATUS\tPID\tUPTIME\tCMD")
		for _, in := range infos {
			fmt.Fprintf(w, "%s\t%s\t%s\t%d\t%s\t%s\n",
				in.ID, in.Name, in.Status, in.PID, uptimeStr(in), in.Cmd)
		}
		w.Flush()

	case "create":
		fs := flag.NewFlagSet("create", flag.ExitOnError)
		name := fs.String("n", "", "session name")
		cmd := fs.String("c", "claude", "command to run")
		dir := fs.String("d", "", "working directory")
		_ = fs.Parse(args[1:])
		if *name == "" {
			fatal(fmt.Errorf("-n name is required"))
		}
		info, err := conn.Create(*name, *cmd, *dir)
		if err != nil {
			fatal(err)
		}
		fmt.Printf("created %s (%s) status=%s\n", info.Name, info.ID, info.Status)

	case "stop", "restart", "delete":
		if len(args) < 2 {
			fatal(fmt.Errorf("usage: protoagent ctl %s <name|id>", args[0]))
		}
		action := map[string]string{"stop": protocol.ActionStop, "restart": protocol.ActionRestart, "delete": protocol.ActionDelete}[args[0]]
		if _, err := conn.Do(action, map[string]any{"id": args[1]}); err != nil {
			fatal(err)
		}
		fmt.Println(args[0], "ok")

	case "log":
		if len(args) < 2 {
			fatal(fmt.Errorf("usage: protoagent ctl log <name|id>"))
		}
		st, err := conn.Attach(args[1])
		if err != nil {
			fatal(err)
		}
		for ev := range st.Ch {
			if ev.Type == protocol.EventOutput {
				data, _ := base64.StdEncoding.DecodeString(ev.Data)
				os.Stdout.Write(data)
			}
		}

	default:
		fatal(fmt.Errorf("unknown ctl command: %s", args[0]))
	}
}

func uptimeStr(in protocol.SessionInfo) string {
	if in.Status != protocol.StatusRunning || in.StartedAt == "" {
		return "-"
	}
	t, err := time.Parse(time.RFC3339, in.StartedAt)
	if err != nil {
		return "-"
	}
	return time.Since(t).Round(time.Second).String()
}
