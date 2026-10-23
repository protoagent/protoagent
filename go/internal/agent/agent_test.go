package agent

import "testing"

func TestClaudePathEncoding(t *testing.T) {
	got := encodeClaudePath("/home/mike/projects/foo")
	if got != "-home-mike-projects-foo" {
		t.Fatalf("got %q", got)
	}
}

func TestOpencodeReadRealDB(t *testing.T) {
	a := Opencode
	ids, err := a.ExistingSessions("/home/mike")
	if err != nil {
		t.Skipf("opencode db not readable: %v", err)
	}
	t.Logf("found %d sessions for /home/mike", len(ids))
}

func TestResumeCommands(t *testing.T) {
	if got := Claude.ResumeCommand("abc"); got != "claude --resume abc" {
		t.Fatalf("claude: %q", got)
	}
	if got := Opencode.ResumeCommand("abc"); got != "opencode --session abc" {
		t.Fatalf("opencode: %q", got)
	}
	if got := Opencode.ResumeCommand(""); got != "opencode" {
		t.Fatalf("empty: %q", got)
	}
}
