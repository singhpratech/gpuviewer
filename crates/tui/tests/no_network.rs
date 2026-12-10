//! "No network calls", enforced at runtime (the dependency half is `deny.toml`'s ban list,
//! checked by CI's `deny` job). Linux: a running collector is sampled through `/proc`
//! while it works, and every socket it holds must be absent from the kernel's inet
//! tables (`/proc/<pid>/net/{tcp,tcp6,udp,udp6,raw,raw6}`) — Unix sockets (the tray's
//! viewer endpoint) and netlink are local; an AF_INET/AF_INET6 socket is a network one.
#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[path = "common/cli.rs"]
mod cli;
use cli::{bin_hermetic, scratch_dir};

/// Inodes of every socket fd `pid` holds right now.
fn socket_inodes(pid: u32) -> HashSet<u64> {
    let mut out = HashSet::new();
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return out;
    };
    for fd in fds.flatten() {
        if let Ok(target) = std::fs::read_link(fd.path()) {
            let t = target.to_string_lossy();
            if let Some(n) = t
                .strip_prefix("socket:[")
                .and_then(|r| r.strip_suffix(']'))
                .and_then(|n| n.parse().ok())
            {
                out.insert(n);
            }
        }
    }
    out
}

/// Inodes of every inet (v4/v6 TCP/UDP/raw) socket in `pid`'s network namespace.
fn inet_inodes(pid: u32) -> HashSet<u64> {
    let mut out = HashSet::new();
    for table in [
        "tcp", "tcp6", "udp", "udp6", "raw", "raw6", "udplite", "udplite6",
    ] {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/net/{table}")) else {
            continue;
        };
        for line in text.lines().skip(1) {
            // sl local rem st tx:rx tr:when retrnsmt uid timeout inode ...
            if let Some(inode) = line.split_whitespace().nth(9).and_then(|v| v.parse().ok()) {
                out.insert(inode);
            }
        }
    }
    out
}

/// Fails if `pid` holds an inet socket now; returns how many sockets it held at all.
fn assert_no_inet(pid: u32, what: &str) -> usize {
    let mine = socket_inodes(pid);
    let inet = inet_inodes(pid);
    let bad: Vec<_> = mine.intersection(&inet).collect();
    assert!(
        bad.is_empty(),
        "{what} (pid {pid}) holds inet sockets {bad:?}"
    );
    mine.len()
}

/// The sampler itself must be able to see an inet socket, or a green run proves nothing:
/// this test process opens one and the same check must flag it.
#[test]
fn the_probe_sees_an_inet_socket() {
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind a loopback socket");
    let me = std::process::id();
    let mine = socket_inodes(me);
    let inet = inet_inodes(me);
    assert!(
        mine.intersection(&inet).next().is_some(),
        "the /proc probe failed to see this test's own UDP socket"
    );
    drop(sock);
}

/// A recording `--json` collector (the tray's child, the GUI's own child) sampled ten
/// times over ~2 s of fast ticks: never an inet socket.
#[test]
fn a_recording_collector_opens_no_network_socket() {
    let dir = scratch_dir("no-network");
    let mut child = bin_hermetic(&dir)
        .args(["--json", "--mock", "--interval", "100"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let pid = child.id();
    // Drain stdout so the collector never blocks on a full pipe; wait for real frames.
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let start = Instant::now();
    let mut frames = 0;
    while frames < 3 && start.elapsed() < Duration::from_secs(30) {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) {
            frames += usize::from(line.contains("\"type\":\"frame\""));
        }
    }
    assert!(frames >= 3, "the collector produced no frames");
    for _ in 0..10 {
        assert_no_inet(pid, "gpuviewer --json");
        std::thread::sleep(Duration::from_millis(200));
        while rx.try_recv().is_ok() {}
    }
    let _ = child.kill();
    let _ = child.wait();
    std::fs::remove_dir_all(&dir).ok();
}
