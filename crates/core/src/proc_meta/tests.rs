use super::*;

// ---- cgroup parsing: realistic cgroup v2 content per runtime ----

#[test]
fn docker_scope_yields_short_id() {
    // systemd cgroup driver, cgroup v2: one `0::` line, docker scope under system.slice.
    let c =
        "0::/system.slice/docker-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d.scope\n";
    assert_eq!(parse_cgroup(c).as_deref(), Some("docker:1a2b3c4d5e6f"));
}

#[test]
fn cri_containerd_and_crio_map_to_k8s() {
    let containerd = "0::/kubepods.slice/kubepods-burstable.slice/\
            kubepods-burstable-pod123.slice/\
            cri-containerd-abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789.scope\n";
    assert_eq!(
        parse_cgroup(containerd).as_deref(),
        Some("k8s:abcdef012345")
    );

    let crio = "0::/kubepods.slice/kubepods-besteffort.slice/\
            crio-fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210.scope\n";
    assert_eq!(parse_cgroup(crio).as_deref(), Some("k8s:fedcba987654"));
}

#[test]
fn kubepods_without_recognizable_id_is_unknown_pod() {
    // The pod-level slice with no container scope: we know it is k8s but not which pod.
    let c = "0::/kubepods.slice/kubepods-besteffort.slice/kubepods-besteffort-pod9f8e.slice\n";
    assert_eq!(parse_cgroup(c).as_deref(), Some("k8s:?"));
}

#[test]
fn libpod_scope_yields_podman() {
    let c = "0::/machine.slice/\
            libpod-0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0.scope\n";
    assert_eq!(parse_cgroup(c).as_deref(), Some("podman:0f1e2d3c4b5a"));
}

#[test]
fn lxc_both_path_layouts_surface_the_name() {
    // cgroupfs driver: `lxc/<name>`.
    let plain = "11:cpuset:/lxc/webserver\n10:devices:/lxc/webserver\n";
    assert_eq!(parse_cgroup(plain).as_deref(), Some("lxc:webserver"));
    // newer LXC: `lxc.payload.<name>`.
    let payload = "0::/lxc.payload.dbnode/system.slice/postgres.service\n";
    assert_eq!(parse_cgroup(payload).as_deref(), Some("lxc:dbnode"));
}

#[test]
fn host_process_is_none() {
    // A plain systemd user-session process: no container marker anywhere.
    let c = "0::/user.slice/user-1000.slice/session-2.scope\n";
    assert_eq!(parse_cgroup(c), None);
    // The init/system path is likewise host.
    assert_eq!(parse_cgroup("0::/system.slice/sshd.service\n"), None);
}

#[test]
fn garbage_and_decoy_ids_are_none() {
    assert_eq!(parse_cgroup(""), None);
    assert_eq!(parse_cgroup("not a cgroup file at all"), None);
    // `docker-` prefix but the id is not hex / too short → not a real container id.
    assert_eq!(
        parse_cgroup("0::/system.slice/docker-notanid.scope\n"),
        None
    );
    assert_eq!(
        parse_cgroup("0::/system.slice/docker-deadbeef.scope\n"),
        None
    );
}

// ---- /proc/<pid>/stat parsing: the comm-with-parens trap ----

#[test]
fn stat_ticks_handles_comm_with_spaces_and_parens() {
    // comm = `(my proc) worker` — contains ") (" and a leading paren. utime=111, stime=22.
    // Layout: pid (comm) state ppid pgrp session tty_nr tpgid flags minflt cminflt
    //         majflt cmajflt utime stime ...
    let line = "1234 ((my proc) worker) S 1 1234 1234 0 -1 4194560 \
                    1000 0 5 0 111 22 0 0 20 0 1 0 9999 123456 789 ...\n";
    assert_eq!(parse_stat_ticks(line), Some(133));
}

#[test]
fn stat_ticks_simple_comm() {
    // Plain comm with no parens: utime=50, stime=10 → 60.
    let line = "980 (python) R 1 980 980 0 -1 4194304 200 0 0 0 50 10 0 0 20 0 8 0 1000 0 0\n";
    assert_eq!(parse_stat_ticks(line), Some(60));
}

#[test]
fn stat_ticks_rejects_truncated_or_garbage() {
    // No closing paren at all.
    assert_eq!(parse_stat_ticks("1234 (python S 1 1 1"), None);
    // Tail too short to reach utime/stime.
    assert_eq!(parse_stat_ticks("1234 (python) S 1 1"), None);
    // utime is non-numeric.
    let bad = "1 (x) S 1 1 1 0 -1 0 0 0 0 0 xx 22 0 0 20 0 1 0 1 0 0\n";
    assert_eq!(parse_stat_ticks(bad), None);
}

// ---- CpuTracker: baseline-then-rate semantics, pruning ----

#[test]
fn cpu_tracker_first_sighting_has_no_baseline() {
    // We cannot read a synthetic /proc here, but the pruning/baseline bookkeeping is
    // exercisable: a never-seen pid sampled from a real /proc still returns None the
    // first time. Sampling our own pid twice would race the scheduler, so we only assert
    // the no-baseline contract on the first read.
    let mut t = CpuTracker::new();
    let me = std::process::id();
    assert_eq!(
        t.sample(me),
        None,
        "first sighting establishes baseline only"
    );
}

#[test]
fn cpu_tracker_prune_drops_dead_pids() {
    let mut t = CpuTracker::new();
    // Seed the map directly to test prune without depending on /proc timing.
    t.seen.insert(111, (10, Instant::now()));
    t.seen.insert(222, (20, Instant::now()));
    t.seen.insert(333, (30, Instant::now()));
    t.prune(&[222]);
    assert!(!t.seen.contains_key(&111));
    assert!(t.seen.contains_key(&222));
    assert!(!t.seen.contains_key(&333));
}

/// Burn CPU on this thread for `ms` so a rate over the window is clearly non-zero.
fn spin(ms: u64) {
    let t = Instant::now();
    let mut x = 0u64;
    while t.elapsed() < std::time::Duration::from_millis(ms) {
        x = std::hint::black_box(x.wrapping_add(1));
    }
}

/// The multi-GPU regression: device B's refresh (which does not list our pid) must
/// not wipe the CPU baseline device A established, and a pid listed by two devices in
/// one pass gets ONE reading, not a near-zero-elapsed second one.
#[test]
fn pid_caches_prune_per_pass_not_per_device() {
    use crate::model::DeviceId;
    let me = std::process::id();
    let (a, b) = (DeviceId("a".into()), DeviceId("b".into()));
    let mut c = PidCaches::new();

    // Pass 1: A lists us (baseline), B lists nothing.
    c.begin_device(&a);
    assert_eq!(c.cpu_pct(me), None, "first sighting is a baseline");
    c.begin_device(&b);
    spin(60);
    // Pass 2 begins with A again: the finished pass listed us, so we survive.
    c.begin_device(&a);
    assert_eq!(c.tracked_cpu_pids(), vec![me]);
    let from_a = c.cpu_pct(me);
    assert!(from_a.is_some_and(|p| p > 0.0), "{from_a:?}");
    // B lists us too in the same pass: the same reading, not a fabricated ~0.
    c.begin_device(&b);
    assert_eq!(c.cpu_pct(me), from_a);

    // Pass 3: nobody lists us → pruned when pass 4 begins.
    c.begin_device(&a);
    c.begin_device(&b);
    c.begin_device(&a);
    assert!(c.tracked_cpu_pids().is_empty());
}

// ---- process identity: uid/passwd/starttime parsers + the fixture-rooted cache ----

#[test]
fn status_uid_is_the_effective_uid() {
    // A setuid helper: real 1000, effective 0 — `ps` shows root, so do we.
    let s = "Name:\tsudo\nUmask:\t0022\nState:\tS (sleeping)\nUid:\t1000\t0\t0\t0\nGid:\t1000\t1000\t1000\t1000\n";
    assert_eq!(parse_status_uid(s), Some(0));
    assert_eq!(
        parse_status_uid("Uid:\t1000\t1000\t1000\t1000\n"),
        Some(1000)
    );
    assert_eq!(parse_status_uid("Name:\tx\n"), None, "no Uid line");
    assert_eq!(parse_status_uid("Uid:\t1000\n"), None, "truncated Uid line");
    assert_eq!(parse_status_uid("Uid:\tabc\tdef\n"), None, "garbage uid");
}

#[test]
fn passwd_parse_skips_junk_and_first_row_wins() {
    let p = "# comment\n\nroot:x:0:0:root:/root:/bin/bash\n\
                 alice:x:1000:1000:Alice:/home/alice:/bin/zsh\n\
                 +nisuser::::::\n\
                 broken-line-without-colons\n\
                 baduid:x:notanumber:1:::\n\
                 alias:x:1000:1000::/:/bin/false\n\
                 :x:1001:1001::/:/bin/false\n";
    let m = parse_passwd(p);
    assert_eq!(m.get(&0).map(String::as_str), Some("root"));
    assert_eq!(
        m.get(&1000).map(String::as_str),
        Some("alice"),
        "duplicate uid: getpwuid returns the first row"
    );
    assert_eq!(m.get(&1001), None, "an empty name is no name");
    assert_eq!(m.len(), 2);
}

#[test]
fn stat_starttime_survives_the_comm_trap() {
    // Field 22 (starttime) = 98765 after a comm containing ") (" and spaces.
    let line = "1234 ((my proc) worker) S 1 1234 1234 0 -1 4194560 \
                    1000 0 5 0 111 22 0 0 20 0 1 0 98765 123456 789\n";
    assert_eq!(parse_stat_starttime(line), Some(98765));
    assert_eq!(parse_stat_starttime("1 (x) S 1 1 1"), None, "truncated");
    assert_eq!(parse_stat_starttime("no parens at all"), None);
}

#[test]
fn btime_and_start_ms_arithmetic() {
    let stat = "cpu  1 2 3 4 5 6 7 0 0 0\ncpu0 1 2 3 4 5 6 7 0 0 0\nintr 5\nbtime 1700000000\nprocesses 9\n";
    assert_eq!(parse_btime(stat), Some(1_700_000_000));
    assert_eq!(parse_btime("cpu 1 2 3\n"), None);
    // 98765 ticks at 100 Hz = 987.65 s after boot.
    assert_eq!(
        start_ms_from(98_765, 1_700_000_000, 100),
        Some(1_700_000_987_650)
    );
    assert_eq!(start_ms_from(1, 1, 0), None, "zero tick rate is no rate");
    assert_eq!(start_ms_from(u64::MAX, 1, 100), None, "overflow refuses");
    assert_eq!(start_ms_from(1, u64::MAX, 100), None, "overflow refuses");
}

#[test]
#[cfg_attr(miri, ignore = "sysconf(_SC_CLK_TCK) is FFI Miri cannot run")]
fn clk_tck_is_a_real_rate_here() {
    // Every Linux arch gpuviewer ships on reports a positive USER_HZ.
    assert!(clk_tck().is_some_and(|hz| hz > 0));
}

/// A throwaway `{root}/proc` + `{root}/etc/passwd` tree.
fn ident_tree(tag: &str) -> std::path::PathBuf {
    let root =
        std::env::temp_dir().join(format!("gpuviewer-procident-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("proc/4521")).unwrap();
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join("proc/stat"), "cpu  1 2 3 4\nbtime 1700000000\n").unwrap();
    std::fs::write(
        root.join("etc/passwd"),
        "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n",
    )
    .unwrap();
    std::fs::write(
        root.join("proc/4521/stat"),
        "4521 (python3) S 1 1 1 0 -1 0 0 0 0 0 50 10 0 0 20 0 8 0 360000 0 0\n",
    )
    .unwrap();
    std::fs::write(
        root.join("proc/4521/status"),
        "Name:\tpython3\nUid:\t1000\t1000\t1000\t1000\n",
    )
    .unwrap();
    root
}

#[test]
fn proc_identity_resolves_user_and_os_start_time() {
    let root = ident_tree("resolve");
    let mut id = ProcIdentity::with_root(&root, Some(100));
    // 360000 ticks / 100 Hz = 3600 s after boot.
    assert_eq!(
        id.lookup(4521),
        (Some("alice".into()), Some(1_700_003_600_000))
    );
    // Gone pid → nothing, never a stale identity.
    assert_eq!(id.lookup(9999), (None, None));
    // Unknown tick rate → start unknown, the user still resolves.
    let mut no_hz = ProcIdentity::with_root(&root, None);
    assert_eq!(no_hz.lookup(4521), (Some("alice".into()), None));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn proc_identity_never_carries_an_owner_across_pid_reuse() {
    let root = ident_tree("reuse");
    let mut id = ProcIdentity::with_root(&root, Some(100));
    assert_eq!(id.lookup(4521).0.as_deref(), Some("alice"));
    // pid 4521 exits and is recycled by a root process with a later start tick.
    std::fs::write(
        root.join("proc/4521/stat"),
        "4521 (Xorg) S 1 1 1 0 -1 0 0 0 0 0 50 10 0 0 20 0 8 0 720000 0 0\n",
    )
    .unwrap();
    std::fs::write(root.join("proc/4521/status"), "Uid:\t0\t0\t0\t0\n").unwrap();
    assert_eq!(
        id.lookup(4521),
        (Some("root".into()), Some(1_700_007_200_000))
    );
    // A uid absent from passwd (LDAP-only user) is None, never a guessed name.
    std::fs::write(
        root.join("proc/4521/stat"),
        "4521 (job) S 1 1 1 0 -1 0 0 0 0 0 50 10 0 0 20 0 8 0 800000 0 0\n",
    )
    .unwrap();
    std::fs::write(root.join("proc/4521/status"), "Uid:\t55555\t55555\t0\t0\n").unwrap();
    assert_eq!(id.lookup(4521).0, None);
    id.prune(&[]);
    assert!(id.per_pid.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "start time needs sysconf(_SC_CLK_TCK), FFI Miri cannot run"
)]
fn proc_identity_on_the_live_system_names_ourselves() {
    // Our own process is always readable: a start time in the past and SOME user
    // resolution attempt that does not panic (CI runners may lack a passwd row).
    let mut id = ProcIdentity::new();
    let (_user, start) = id.lookup(std::process::id());
    let start = start.expect("own /proc/self/stat is readable");
    assert!(
        start <= crate::model::now_ms() + 2_000,
        "start is not in the future"
    );
    assert!(
        start > 1_000_000_000_000,
        "start is a plausible unix-ms date"
    );
}

#[test]
fn cmdline_reduces_argv0_and_redacts_secrets() {
    let raw = b"/usr/bin/python3\0train.py\0--cfg\0big.yaml\0--hf-token=hf_abc123\0--password\0hunter2\0WANDB_API_KEY=xyz\0--data\0s3://AKIA:secret@bucket/path\0";
    assert_eq!(
            parse_cmdline(raw).as_deref(),
            Some("python3 train.py --cfg big.yaml --hf-token=*** --password *** WANDB_API_KEY=*** --data s3://***@bucket/path")
        );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "resident bytes need sysconf(_SC_PAGESIZE), FFI Miri cannot run"
)]
fn host_fields_parse_and_read_for_this_process() {
    assert_eq!(
        parse_statm_resident_pages("1000 250 30 1 0 400 0"),
        Some(250)
    );
    assert_eq!(parse_statm_resident_pages("1000"), None);
    assert_eq!(parse_stat_ppid("42 (a) b) S 7 1 1"), Some(7));
    let (ppid, rss) = host_of(std::process::id());
    assert!(ppid.is_some_and(|p| p > 0), "our own parent is readable");
    assert!(
        rss.is_some_and(|r| r > 1 << 20),
        "a test binary has >1 MiB resident"
    );
}

#[test]
fn cmdline_empty_is_none_and_long_is_capped() {
    assert_eq!(parse_cmdline(b""), None);
    assert_eq!(
        parse_cmdline(b"\0\0"),
        None,
        "kernel threads have an empty cmdline"
    );
    let long = format!("prog\0{}", "x".repeat(1000));
    let out = parse_cmdline(long.as_bytes()).unwrap();
    assert_eq!(
        out.chars().count(),
        CMDLINE_MAX_CHARS + 1,
        "cap plus the ellipsis"
    );
    assert!(out.ends_with('…'));
}

/// Cycle-2 grading: a process's /proc-sourced "—" never said why. A pid whose /proc
/// entry is invisible here is `proc_unreadable` on every such column; a visible one
/// with no CPU% yet is on its first reading; present columns carry no cause.
#[test]
fn proc_absences_say_why_a_host_column_is_blank() {
    use crate::absence::cause;
    let root = std::env::temp_dir().join(format!("gpv-procabs-{}", std::process::id()));
    std::fs::create_dir_all(root.join("42")).unwrap();
    std::fs::write(root.join("42/stat"), "42 (x) S 1").unwrap();
    let mut seen = crate::model::ProcessSample {
        pid: 42,
        user: Some("me".into()),
        ..Default::default()
    };
    note_proc_absences_at(&root, &mut seen);
    assert_eq!(seen.absence_cause("cpu_pct"), Some(cause::FIRST_SAMPLE));
    assert_eq!(seen.absence_cause("user"), None);
    let mut hidden = crate::model::ProcessSample {
        pid: 43,
        ..Default::default()
    };
    note_proc_absences_at(&root, &mut hidden);
    for f in ["cpu_pct", "user", "start_ms", "cmdline", "host_mem_bytes"] {
        assert_eq!(hidden.absence_cause(f), Some(cause::PROC_UNREADABLE), "{f}");
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// Checklist cycle 3 (4.2): user names and LXC labels ride on every process row of every
/// NDJSON frame, so they are bounded in bytes (an ellipsis marks the cut) like command
/// lines — a hand-edited passwd row or a `NAME_MAX` cgroup directory cannot grow a frame
/// without bound. Ordinary ones are untouched.
#[test]
fn user_names_and_lxc_labels_are_byte_capped() {
    let max = crate::redact::LABEL_MAX_BYTES + "…".len();
    let long = "u".repeat(300);
    let users = parse_passwd(&format!(
        "{long}:x:1000:1000::/home/x:/bin/sh\nbob:x:1001:1001::/:/bin/sh\n"
    ));
    let cut = &users[&1000];
    assert!(cut.len() <= max, "{}", cut.len());
    assert!(cut.ends_with('…') && cut.starts_with("uuu"));
    assert_eq!(users[&1001], "bob");
    let label = parse_cgroup(&format!("0::/lxc.payload.{}\n", "容".repeat(85))).unwrap();
    assert!(
        label.starts_with("lxc:容") && label.ends_with('…'),
        "{label}"
    );
    assert!(label.len() <= max, "{}", label.len());
    assert_eq!(
        parse_cgroup("0::/lxc.payload.web01\n").as_deref(),
        Some("lxc:web01")
    );
}
