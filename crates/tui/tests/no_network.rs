//! "No network calls", enforced at runtime (the dependency half is `deny.toml`'s ban list,
//! checked by CI's `deny` job). Linux: a running collector and the interactive TUI (in a
//! pty) are sampled through `/proc` while they work, and every socket it holds must be absent from the kernel's inet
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

/// Drain a non-blocking pty master for `dur`, appending what the TUI drew to `screen`.
fn pump(term: &mut std::fs::File, screen: &mut Vec<u8>, dur: Duration) {
    let until = Instant::now() + dur;
    let mut buf = [0u8; 65536];
    while Instant::now() < until {
        match std::io::Read::read(term, &mut buf) {
            Ok(n) if n > 0 => screen.extend_from_slice(&buf[..n]),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// The interactive TUI — the path the `--json` sampler above never exercises — run in a
/// real pty, recording, and driven through the overview, the info panel, help, the
/// timeline, a drill into replay and back to live: sampled through `/proc` after every
/// key, it never holds an inet socket. (`tools/trace-no-inet.sh` traces the same walk
/// with `strace -f` in CI's launch-smoke, which also catches a socket opened and closed
/// between two samples.)
#[test]
fn the_interactive_tui_opens_no_network_socket() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let dir = scratch_dir("no-network-tui");
    let (mut master, mut slave) = (-1, -1);
    let ws = libc::winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty writes two fresh fds; null name/termios are allowed.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &ws,
        )
    };
    assert_eq!(rc, 0, "openpty");
    for fd in [master, slave] {
        // SAFETY: plain fcntl on fds this test owns; a leaked master would keep the
        // terminal (and another test's child) alive.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: both fds were just returned by openpty and are owned only here.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let mut cmd = bin_hermetic(&dir);
    cmd.args(["--mock", "--interval", "200"])
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn gpuviewer");
    drop(cmd);
    drop(slave);
    let pid = child.id();
    let mut term = std::fs::File::from(master);
    let fd = term.as_raw_fd();
    // SAFETY: plain fcntl on an fd this test owns.
    unsafe {
        libc::fcntl(
            fd,
            libc::F_SETFL,
            libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
        )
    };
    let mut screen = Vec::new();
    pump(&mut term, &mut screen, Duration::from_secs(3));
    // overview on/off, info on/off, help on/off, timeline, Enter = replay there, back to live.
    for key in ["o", "o", "i", "i", "?", "?", "t", "\r", "r"] {
        assert!(
            child.try_wait().unwrap().is_none(),
            "the TUI exited before {key:?}"
        );
        std::io::Write::write_all(&mut term, key.as_bytes()).unwrap();
        pump(&mut term, &mut screen, Duration::from_millis(600));
        assert_no_inet(pid, &format!("the TUI after {key:?}"));
    }
    std::io::Write::write_all(&mut term, b"q").unwrap();
    let t = Instant::now();
    let status = loop {
        pump(&mut term, &mut screen, Duration::from_millis(50));
        if let Some(s) = child.try_wait().unwrap() {
            break Some(s);
        }
        if t.elapsed() > Duration::from_secs(20) {
            break None;
        }
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let drawn = String::from_utf8_lossy(&screen);
    // The keys really drove it: a green sample of a TUI stuck on its first screen proves
    // nothing about the timeline and replay paths.
    for view in ["TIMELINE", "REPLAY"] {
        assert!(drawn.contains(view), "the TUI never drew {view}");
    }
    let status = status.expect("the TUI did not quit on 'q' within 20 s");
    assert!(status.success(), "the TUI exited {status}");
    std::fs::remove_dir_all(&dir).ok();
}
