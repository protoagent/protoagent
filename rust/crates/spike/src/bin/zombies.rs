use std::io::Read;

fn zombies_with_ppid(me: i32) -> Vec<i32> {
    let mut out = vec![];
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let pid: i32 = match e.file_name().to_string_lossy().parse() {
            Ok(p) => p,
            Err(_) => continue,
        };
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        if let Some(rest) = stat.rsplit_once(')') {
            let f: Vec<&str> = rest.1.split_whitespace().collect();
            if f.len() > 1 {
                let ppid: i32 = f[1].parse().unwrap_or(0);
                if ppid == me && f[0] == "Z" {
                    out.push(pid);
                }
            }
        }
    }
    out
}

fn main() {
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    let me = std::process::id() as i32;
    println!("[zombie] subreaper установлен, pid={me}");

    let st = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 0.7 & exit")
        .spawn()
        .unwrap()
        .wait();
    println!("[zombie] ребёнок вышел, бросив внука: {st:?}");

    let mut reaped = 0;
    let any = nix::unistd::Pid::from_raw(-1);
    let flags = Some(nix::sys::wait::WaitPidFlag::WNOHANG);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match nix::sys::wait::waitpid(any, flags) {
            Ok(nix::sys::wait::WaitStatus::Exited(_, _))
            | Ok(nix::sys::wait::WaitStatus::Signaled(_, _, _)) => reaped += 1,
            _ => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
        if zombies_with_ppid(me).is_empty() && reaped >= 1 {
            break;
        }
    }
    let z = zombies_with_ppid(me);
    println!("[zombie] reaped: {reaped}, зомби осталось: {}", z.len());
    if reaped >= 1 && z.is_empty() {
        println!("[zombie] PASS: внук репарентнут к subreaper и почищен");
    } else {
        println!("[zombie] FAIL");
        std::process::exit(1);
    }
    let _ = std::io::stdin().read(&mut [0u8; 0]);
}
