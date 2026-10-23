package term

import (
	"os"
	"os/exec"
	"strings"
	"syscall"
)

type Emulator struct {
	Bin  string
	Args []string
}

var candidates = []Emulator{
	{"gnome-terminal", []string{"--"}},
	{"konsole", []string{"-e"}},
	{"xfce4-terminal", []string{"-x"}},
	{"tilix", []string{"-e"}},
	{"alacritty", []string{"-e"}},
	{"kitty", nil},
	{"wezterm", []string{"start", "--"}},
	{"x-terminal-emulator", []string{"-e"}},
	{"xterm", []string{"-e"}},
}

func Pick() (Emulator, bool) {
	if t := os.Getenv("TERMINAL"); t != "" && !strings.Contains(t, string(os.PathSeparator)) {
		if p, err := exec.LookPath(t); err == nil {
			return Emulator{Bin: p, Args: []string{"-e"}}, true
		}
	}
	for _, c := range candidates {
		if p, err := exec.LookPath(c.Bin); err == nil {
			c.Bin = p
			return c, true
		}
	}
	return Emulator{}, false
}

func TrySpawnWindow(workdir string, argv []string) (bool, error) {
	emu, ok := Pick()
	if !ok {
		return false, nil
	}
	cmd := exec.Command(emu.Bin, append(emu.Args, argv...)...)
	cmd.Dir = workdir
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if err := cmd.Start(); err != nil {
		return true, err
	}
	go cmd.Wait()
	return true, nil
}
