//! M6 stage 4 without real SSH: the node is a second `protoagentd` on its own socket, and
//! `ssh` is a fake on PATH. It answers `protoagent node-info` per test case and serves
//! `-N -L local:remote` with a small unix-socket forwarder, so killing it is killing the tunnel.
//! Separate file: PATH and PROTOAGENT_HOME are process-global.

use protoagent_core::daemon::{new_assignment, open_assignment};
use protoagent_core::nodes::{self, NodeState, Step};
use protoagent_core::tunnel::Tunnel;
use protoagent_protocol::client::Connection;
use protoagent_protocol::NewAssignment;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FWD: &str = r#"
import os, socket, sys, threading
a = sys.argv
local, remote = a[a.index('-L') + 1].split(':', 1)
# real ssh writes a line per channel it cannot open; unread, a full pipe blocks it
if os.path.exists(os.path.join(os.path.dirname(a[0]), 'noisy')):
    sys.stderr.write('channel 2: open failed: connect failed\n' * 6000)
    sys.stderr.flush()
try:
    os.unlink(local)
except OSError:
    pass
srv = socket.socket(socket.AF_UNIX)
srv.bind(local)
srv.listen(16)
def pipe(x, y):
    try:
        while True:
            d = x.recv(65536)
            if not d:
                break
            y.sendall(d)
    except OSError:
        pass
    for z in (x, y):
        try:
            z.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
while True:
    c, _ = srv.accept()
    u = socket.socket(socket.AF_UNIX)
    try:
        u.connect(remote)
    except OSError as e:
        # as ssh: the channel fails, the tunnel stays
        sys.stderr.write('channel 3: open failed: connect failed: %s\n' % e)
        c.close()
        continue
    threading.Thread(target=pipe, args=(c, u), daemon=True).start()
    threading.Thread(target=pipe, args=(u, c), daemon=True).start()
"#;

fn wait_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn alive(pid: i32) -> bool {
    protoagent_sys::proc_info(pid).is_some_and(|p| !p.zombie)
}

struct Cleanup {
    node: Child,
    dir: std::path::PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        // SIGTERM: the node daemon stops its agents on the way out
        // SAFETY: plain integers; a gone pid yields ESRCH.
        unsafe { libc::kill(self.node.id() as i32, libc::SIGTERM) };
        let _ = self.node.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn steps(host: &str) -> (Vec<(Step, bool)>, Result<nodes::Node, NodeState>) {
    let mut seen = Vec::new();
    let r = nodes::check("n1", host, &mut |s, r| seen.push((s, r.is_ok())));
    (seen, r)
}

fn numbers(out: &[u8]) -> Vec<u64> {
    String::from_utf8_lossy(out)
        .lines()
        .filter_map(|l| l.trim().strip_prefix('n')?.parse().ok())
        .collect()
}

#[test]
fn add_states_and_tunnel_reconnect() {
    let dir = std::env::temp_dir().join(format!("pa-nt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (client, node_home, bin) = (dir.join("c"), dir.join("n"), dir.join("b"));
    for d in [&client, &node_home, &bin, &dir.join("h")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::env::set_var("PROTOAGENT_HOME", &client);
    std::env::set_var("HOME", dir.join("h"));
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    std::env::set_var("PATH", path);

    let node_daemon = || {
        let err = std::fs::File::options()
            .create(true)
            .append(true)
            .open(node_home.join("daemon.err"))
            .unwrap();
        Command::new(env!("CARGO_BIN_EXE_protoagentd"))
            .env("PROTOAGENT_HOME", &node_home)
            .env_remove("PROTOAGENT_RESUME_ON_START")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .process_group(0)
            .spawn()
            .unwrap()
    };
    let mut cleanup = Cleanup {
        node: node_daemon(),
        dir: dir.clone(),
    };
    let node_sock = node_home.join("daemon.sock");
    wait_for("node daemon", Duration::from_secs(10), || {
        Connection::available_at(&node_sock)
    });

    std::fs::write(bin.join("fwd.py"), FWD).unwrap();
    let info = format!(
        r#"{{"socket":"{}","proto":{},"version":"9.9.9"}}"#,
        node_sock.display(),
        protoagent_protocol::PROTO_VERSION
    );
    std::fs::write(bin.join("info.json"), info).unwrap();
    let b = bin.display();
    let ssh = format!(
        r#"#!/bin/sh
echo "$*" >> {b}/ssh.args
for a in "$@"; do
  [ "$a" = -N ] && {{ echo $$ > {b}/ssh.pid; exec python3 {b}/fwd.py "$@"; }}
done
case $(cat {b}/mode) in
  ok) cat {b}/info.json ;;
  denied) echo 'mike@node: Permission denied (publickey).' >&2; exit 255 ;;
  hostkey) echo 'Host key verification failed.' >&2; exit 255 ;;
  noproto) echo 'bash: line 1: protoagent: command not found' >&2; exit 127 ;;
  old) echo '{{"socket":"/x","proto":1,"version":"0.0.1"}}' ;;
esac
"#
    );
    std::fs::write(bin.join("ssh"), ssh).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mode = |m: &str| std::fs::write(bin.join("mode"), m).unwrap();

    // the add-node steps, one failure each
    mode("denied");
    let (s, r) = steps("mike@node");
    assert_eq!(s, [(Step::Ssh, false)]);
    assert!(matches!(r, Err(NodeState::AuthFailed { .. })), "{r:?}");
    mode("hostkey");
    let (s, r) = steps("mike@node");
    assert_eq!(s, [(Step::Ssh, false)]);
    assert!(matches!(r, Err(NodeState::HostKeyUnknown { .. })), "{r:?}");
    mode("noproto");
    let (s, r) = steps("mike@node");
    assert_eq!(s, [(Step::Ssh, true), (Step::Protoagent, false)]);
    assert!(matches!(r, Err(NodeState::NoProtoagent { .. })), "{r:?}");
    mode("old");
    let (s, r) = steps("mike@node");
    assert_eq!(
        s,
        [
            (Step::Ssh, true),
            (Step::Protoagent, true),
            (Step::Version, false)
        ]
    );
    assert_eq!(
        r.unwrap_err(),
        NodeState::Outdated {
            node_version: "0.0.1".into(),
            node_proto: Some(1)
        }
    );
    mode("ok");
    let (s, r) = steps("mike@node");
    let all = [Step::Ssh, Step::Protoagent, Step::Version, Step::Socket];
    assert_eq!(s, all.map(|s| (s, true)));
    let n = r.unwrap();
    assert_eq!(n.socket, node_sock.display().to_string());
    nodes::add(n).unwrap();
    let args = std::fs::read_to_string(bin.join("ssh.args")).unwrap();
    assert!(
        args.lines()
            .all(|l| l.contains("BatchMode=yes") && l.contains("-- mike@node")),
        "{args}"
    );
    assert!(
        !args.contains("StrictHostKeyChecking"),
        "host keys are ssh's business"
    );

    // a session on the node, attached through the tunnel
    let tunnel = Tunnel::start(nodes::get("n1").unwrap(), true);
    tunnel.wait_connected(Duration::from_secs(20)).unwrap();
    let wd = node_home.join("work");
    let agents = wd.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("counter.toml"),
        "name = \"counter\"\nlaunch = \"i=0; while :; do echo n$i; i=$((i+1)); sleep 0.05; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = wd.to_string_lossy().to_string();
    let mut conn = tunnel.connect().unwrap();
    let spec = NewAssignment {
        name: "job".into(),
        agent: "counter".into(),
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, false, None).unwrap();
    open_assignment(&mut conn, &wd, "job").unwrap();
    let mut stream = tunnel.connect().unwrap().attach(&a.id).unwrap();
    let mut out = Vec::new();
    wait_for("output through the tunnel", Duration::from_secs(10), || {
        let _ = stream.pump(&mut out);
        numbers(&out).len() > 10
    });

    // kill the ssh process: the tunnel comes back, attach goes on from its cursor
    let pid: i32 = std::fs::read_to_string(bin.join("ssh.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: plain integers; the pid is our fake ssh.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    wait_for("the stream breaks", Duration::from_secs(10), || {
        stream.pump(&mut out).is_err()
    });
    let mut words = Vec::new();
    wait_for("tunnel back", Duration::from_secs(20), || {
        let st = tunnel.state();
        if words.last() != Some(&st.word()) {
            words.push(st.word());
        }
        st == NodeState::Connected && words.len() > 1
    });
    assert!(words.contains(&"reconnecting"), "{words:?}");
    assert!(
        tunnel.connect().is_ok(),
        "connections go through the new ssh"
    );
    let cursor = stream.cursor;
    let mut stream = tunnel.connect().unwrap().attach_at(&a.id, cursor).unwrap();
    stream.cursor = cursor;
    let before = numbers(&out).len();
    wait_for("output after reconnect", Duration::from_secs(10), || {
        let _ = stream.pump(&mut out);
        numbers(&out).len() > before + 10
    });
    let seq = numbers(&out);
    assert!(
        seq.windows(2).all(|w| w[1] == w[0] + 1),
        "no line lost or repeated across the reconnect: {seq:?}"
    );

    // a noisy ssh: 200 KB on stderr before it serves; read as it comes, the tunnel comes up
    std::fs::write(bin.join("noisy"), "").unwrap();
    let pid: i32 = std::fs::read_to_string(bin.join("ssh.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: plain integers; the pid is our fake ssh.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    wait_for(
        "reconnect through a noisy ssh",
        Duration::from_secs(30),
        || {
            let new = std::fs::read_to_string(bin.join("ssh.pid")).unwrap_or_default();
            new.trim() != pid.to_string() && tunnel.state() == NodeState::Connected
        },
    );
    assert!(tunnel.connect().is_ok());
    std::fs::remove_file(bin.join("noisy")).unwrap();

    // the node's daemon dies, ssh lives on: the health check takes the tunnel down, and it
    // comes back once the daemon is up again (in real life `node-info` on reconnect starts it)
    // SAFETY: plain integers; the pid is the node daemon we started.
    unsafe { libc::kill(cleanup.node.id() as i32, libc::SIGTERM) };
    let _ = cleanup.node.wait();
    wait_for("dead node daemon noticed", Duration::from_secs(20), || {
        tunnel.state() != NodeState::Connected
    });
    cleanup.node = node_daemon();
    wait_for(
        "tunnel back to the new daemon",
        Duration::from_secs(40),
        || tunnel.state() == NodeState::Connected,
    );
    assert!(tunnel.connect().and_then(|mut c| c.list()).is_ok());

    // removing the node closes its tunnel
    let pid: i32 = std::fs::read_to_string(bin.join("ssh.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid));
    assert!(nodes::remove("n1").unwrap());
    wait_for("ssh killed on remove", Duration::from_secs(5), || {
        !alive(pid)
    });
    assert!(tunnel.connect().is_err() || !Connection::available_at(tunnel.sock()));
}
