package cli

import (
	"bufio"
	"flag"
	"fmt"
	"os"
	"strings"
	"text/tabwriter"
	"time"

	"protoagent/internal/agent"
	"protoagent/internal/assignment"
	"protoagent/internal/attach"
	"protoagent/internal/client"
	"protoagent/internal/protocol"
)

func Dispatch(cmd string, args []string) {
	switch cmd {
	case "new":
		runNew(args)
	case "open":
		runOpen(args)
	case "attach":
		runAttach(args)
	case "ls":
		runLs(args)
	case "rm":
		runRm(args)
	case "sync":
		runSync()
	case "set-id":
		runSetID(args)
	case "id":
		runShowID(args)
	default:
		fatal(fmt.Errorf("unknown command: %s", cmd))
	}
}

func fatal(err error) {
	fmt.Fprintln(os.Stderr, "error:", err)
	os.Exit(1)
}

var valueFlags = map[string]bool{
	"a": true, "n": true, "d": true, "c": true,
	"agent": true, "name": true, "dir": true, "cmd": true, "workdir": true,
}

func reorderArgs(args []string) []string {
	var flags, rest []string
	for i := 0; i < len(args); i++ {
		a := args[i]
		if a == "--" {
			rest = append(rest, args[i+1:]...)
			break
		}
		if strings.HasPrefix(a, "-") && a != "-" {
			name := strings.TrimLeft(a, "-")
			flags = append(flags, a)
			if !strings.Contains(name, "=") && valueFlags[name] && i+1 < len(args) {
				flags = append(flags, args[i+1])
				i++
			}
			continue
		}
		rest = append(rest, a)
	}
	return append(flags, rest...)
}

func mustStore(dir string) *assignment.Store {
	st, err := assignment.Open(dir)
	if err != nil {
		fatal(err)
	}
	return st
}

func runNew(args []string) {
	fs := flag.NewFlagSet("new", flag.ExitOnError)
	agentName := fs.String("a", "claude", "agent: claude|opencode")
	name := fs.String("n", "", "assignment name")
	dir := fs.String("d", "", "working directory (default: cwd)")
	noAttach := fs.Bool("no-attach", false, "run in background without attaching")
	_ = fs.Parse(reorderArgs(args))

	workdir := *dir
	if workdir == "" {
		wd, err := os.Getwd()
		if err != nil {
			fatal(err)
		}
		workdir = wd
	}

	ag, err := agent.Parse(*agentName)
	if err != nil {
		fatal(err)
	}
	store := mustStore(workdir)

	if *name == "" {
		*name = fmt.Sprintf("%s-%s", ag, assignment.NewID()[:4])
	}
	if store.NameTaken(*name) {
		fatal(fmt.Errorf("assignment %q already exists", *name))
	}

	conn, err := client.New()
	if err != nil {
		fatal(err)
	}
	defer conn.Close()

	marker, _ := ag.Snapshot(workdir)

	asg := &assignment.Assignment{
		ID:        assignment.NewID(),
		Name:      *name,
		Agent:     string(ag),
		Workdir:   store.Workdir,
		Status:    assignment.StatusCreated,
		CreatedAt: time.Now().Format(time.RFC3339),
	}
	if err := store.Save(asg); err != nil {
		fatal(err)
	}

	if _, err := conn.Create(asg.ID, ag.LaunchCommand(), workdir); err != nil {
		asg.Status = "failed"
		_ = store.Save(asg)
		fatal(err)
	}

	fmt.Printf("launched %s session %q (%s)\n", ag, asg.Name, asg.ID)
	if !*noAttach {
		go discoverAndSave(store, asg, ag, marker, conn)
		attachTo(conn, asg.ID)
	} else {
		discoverAndSave(store, asg, ag, marker, conn)
	}
}

func discoverAndSave(store *assignment.Store, asg *assignment.Assignment, ag agent.Agent, marker agent.Marker, conn *client.Conn) {
	id, err := ag.DiscoverNew(asg.Workdir, marker, 30*time.Second)
	if err != nil {
		return
	}
	fresh, err := store.Get(asg.ID)
	if err != nil {
		return
	}
	fresh.AgentSessionID = id
	fresh.Status = assignment.StatusRunning
	_ = store.Save(fresh)
}

func attachTo(conn *client.Conn, key string) {
	st, err := conn.Attach(key)
	if err != nil {
		fatal(err)
	}
	err = attach.Interactive(st)
	fmt.Println("\r\n[detached]")
	if err != nil && err != attach.ErrDetached {
		fmt.Println("attach ended:", err)
	}
}

func ensureDaemonSession(conn *client.Conn, store *assignment.Store, asg *assignment.Assignment) error {
	infos, err := conn.List()
	if err != nil {
		return err
	}
	running := false
	exists := false
	for _, in := range infos {
		if in.Name != asg.ID {
			continue
		}
		exists = true
		if in.Status == protocol.StatusRunning {
			running = true
		}
		break
	}

	if exists && !running {
		_, _ = conn.Do(protocol.ActionDelete, map[string]any{"id": asg.ID})
	}
	if running {
		return nil
	}

	ag, err := agent.Parse(asg.Agent)
	if err != nil {
		return err
	}
	cmdStr := ag.ResumeCommand(asg.AgentSessionID)
	if _, err := conn.Create(asg.ID, cmdStr, asg.Workdir); err != nil {
		return err
	}
	asg.LastOpenedAt = time.Now().Format(time.RFC3339)
	asg.Status = assignment.StatusRunning
	return store.Save(asg)
}

func runOpen(args []string) {
	fs := flag.NewFlagSet("open", flag.ExitOnError)
	noAttach := fs.Bool("no-attach", false, "ensure running in background without attaching")
	_ = fs.Parse(reorderArgs(args))
	rest := fs.Args()
	if len(rest) < 1 {
		fatal(fmt.Errorf("usage: protoagent open <name|id>"))
	}
	wd, _ := os.Getwd()
	store := mustStore(wd)
	asg, err := store.Get(rest[0])
	if err != nil {
		fatal(err)
	}

	conn, err := client.New()
	if err != nil {
		fatal(err)
	}
	defer conn.Close()

	if err := ensureDaemonSession(conn, store, asg); err != nil {
		fatal(err)
	}
	if *noAttach {
		return
	}
	attachTo(conn, asg.ID)

	fresh, _ := store.Get(asg.ID)
	if fresh != nil {
		fresh.Status = assignment.StatusIdle
		_ = store.Save(fresh)
	}
}

func runAttach(args []string) {
	fs := flag.NewFlagSet("attach", flag.ExitOnError)
	workdir := fs.String("workdir", "", "assignment folder (default: cwd)")
	_ = fs.Parse(reorderArgs(args))
	rest := fs.Args()
	if len(rest) < 1 {
		fatal(fmt.Errorf("usage: protoagent attach <name|id>"))
	}
	wd := *workdir
	if wd == "" {
		var err error
		wd, err = os.Getwd()
		if err != nil {
			fatal(err)
		}
	}
	store := mustStore(wd)
	asg, err := store.Get(rest[0])
	if err != nil {
		fatal(err)
	}

	conn, err := client.New()
	if err != nil {
		fatal(err)
	}
	defer conn.Close()

	if err := ensureDaemonSession(conn, store, asg); err != nil {
		fatal(err)
	}

	st, err := conn.Attach(asg.ID)
	if err != nil {
		fatal(err)
	}
	aerr := attach.Interactive(st)

	reason := "session ended"
	if aerr == attach.ErrDetached {
		reason = "detached (ctrl-])"
	} else if aerr != nil {
		reason = "attach error: " + aerr.Error()
	}
	fmt.Printf("\r\n[protoagent] %s — press Enter to close\r\n", reason)
	reader := bufio.NewReader(os.Stdin)
	_, _ = reader.ReadString('\n')
}

func runLs(args []string) {
	fs := flag.NewFlagSet("ls", flag.ExitOnError)
	all := fs.Bool("all", false, "list all assignments across folders (from index)")
	_ = fs.Parse(reorderArgs(args))

	w := tabwriter.NewWriter(os.Stdout, 2, 4, 2, ' ', 0)
	if *all {
		entries, err := assignment.IndexEntries()
		if err != nil {
			fatal(err)
		}
		fmt.Fprintln(w, "NAME\tAGENT\tSTATUS\tSESSION ID\tFOLDER\tUPDATED")
		for _, e := range entries {
			sid := e.AgentSessionID
			if len(sid) > 16 {
				sid = sid[:16] + "…"
			}
			fmt.Fprintf(w, "%s\t%s\t%s\t%s\t%s\t%s\n",
				e.Name, e.Agent, e.Status, sid, e.Workdir, e.UpdatedAt)
		}
		w.Flush()
		return
	}

	wd, _ := os.Getwd()
	store := mustStore(wd)
	list, err := store.List()
	if err != nil {
		fatal(err)
	}

	daemonStatus := map[string]string{}
	if conn, err := client.New(); err == nil {
		if infos, err := conn.List(); err == nil {
			for _, in := range infos {
				daemonStatus[in.Name] = in.Status
			}
		}
		conn.Close()
	}

	fmt.Fprintln(w, "NAME\tAGENT\tSTATUS\tSESSION ID\tUPDATED")
	for _, a := range list {
		status := a.Status
		if s, ok := daemonStatus[a.ID]; ok {
			status = s
		}
		sid := a.AgentSessionID
		if len(sid) > 16 {
			sid = sid[:16] + "…"
		}
		fmt.Fprintf(w, "%s\t%s\t%s\t%s\t%s\n", a.Name, a.Agent, status, sid, a.UpdatedAt)
	}
	w.Flush()
}

func runSync() {
	kept, dropped, refreshed, err := assignment.IndexSync()
	if err != nil {
		fatal(err)
	}
	fmt.Printf("index: %d kept (%d refreshed), %d dropped\n", kept, refreshed, dropped)
}

func runRm(args []string) {
	if len(args) < 1 {
		fatal(fmt.Errorf("usage: protoagent rm <name|id>"))
	}
	wd, _ := os.Getwd()
	store := mustStore(wd)
	asg, err := store.Get(args[0])
	if err != nil {
		fatal(err)
	}
	if conn, err := client.New(); err == nil {
		_, _ = conn.Do(protocol.ActionDelete, map[string]any{"id": asg.ID})
		conn.Close()
	}
	if err := store.Delete(asg.ID); err != nil {
		fatal(err)
	}
	fmt.Println("deleted", asg.Name)
}

func runSetID(args []string) {
	if len(args) < 2 {
		fatal(fmt.Errorf("usage: protoagent set-id <name|id> <agent-session-id>"))
	}
	wd, _ := os.Getwd()
	store := mustStore(wd)
	asg, err := store.Get(args[0])
	if err != nil {
		fatal(err)
	}
	asg.AgentSessionID = args[1]
	if err := store.Save(asg); err != nil {
		fatal(err)
	}
	fmt.Printf("linked %s -> %s\n", asg.Name, asg.AgentSessionID)
}

func runShowID(args []string) {
	if len(args) < 1 {
		fatal(fmt.Errorf("usage: protoagent id <name|id>"))
	}
	wd, _ := os.Getwd()
	store := mustStore(wd)
	asg, err := store.Get(args[0])
	if err != nil {
		fatal(err)
	}
	fmt.Println(asg.AgentSessionID)
}
