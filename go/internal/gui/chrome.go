package gui

import (
	"fmt"
	"os"
	"os/exec"
	"time"

	"protoagent/internal/assignment"
)

func chromeBinary() (string, error) {
	if v := os.Getenv("CHROME_BIN"); v != "" {
		if _, err := os.Stat(v); err == nil {
			return v, nil
		}
	}
	for _, b := range []string{"google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome"} {
		if p, err := exec.LookPath(b); err == nil {
			return p, nil
		}
	}
	return "", fmt.Errorf("chrome/chromium not found (set CHROME_BIN)")
}

func openAppWindow(url string) error {
	bin, err := chromeBinary()
	if err != nil {
		return err
	}
	if err := os.MkdirAll(assignment.Home(), 0o755); err != nil {
		return err
	}
	profile, err := os.MkdirTemp(assignment.Home(), "chrome-profile-*")
	if err != nil {
		return err
	}
	cmd := exec.Command(bin,
		"--app="+url,
		"--window-size=1180,780",
		"--user-data-dir="+profile,
		"--no-first-run",
		"--no-default-browser-check",
		"--disable-features=Translate",
	)
	if err := cmd.Start(); err != nil {
		os.RemoveAll(profile)
		return fmt.Errorf("chrome launch failed: %w", err)
	}
	done := make(chan struct{})
	go func() {
		cmd.Wait()
		close(done)
	}()
	select {
	case <-done:
		os.RemoveAll(profile)
		return fmt.Errorf("chrome exited immediately (is another instance using the profile?)")
	case <-time.After(2 * time.Second):
	}
	go func() {
		<-done
		time.Sleep(300 * time.Millisecond)
		os.RemoveAll(profile)
		os.Exit(0)
	}()
	return nil
}
