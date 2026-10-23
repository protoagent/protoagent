fn main() {
    let cg = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    println!("[cgroup] /proc/self/cgroup: {}", cg.trim());
    let ctl = std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
    println!(
        "[cgroup] доступные контроллеры в нашем виде: {}",
        ctl.trim()
    );
    let st = std::process::Command::new("systemd-run")
        .args(["--user", "--scope", "-p", "MemoryMax=16M", "true"])
        .status();
    match st {
        Ok(s) if s.success() => {
            println!("[cgroup] systemd-run --user --scope: OK → бюджеты через cgroup доступны")
        }
        other => println!("[cgroup] systemd-run: {:?} → fallback prlimit", other),
    }
}
