use super::*;
use crate::fuzz::Rng;

/// A `/proc/<pid>/stat` line with the given comm and fields 14/15/22 set.
fn stat_line(comm: &str, utime: u64, stime: u64, start: u64) -> String {
    // Fields 3..=52: state, then 49 numeric fields (field N at tail index N-3).
    let mut tail: Vec<String> = vec!["S".into()];
    for n in 4..=52u64 {
        tail.push(
            match n {
                14 => utime,
                15 => stime,
                22 => start,
                _ => n * 7,
            }
            .to_string(),
        );
    }
    format!("4242 ({comm}) {}", tail.join(" "))
}

fn evil_comm(rng: &mut Rng) -> String {
    const PARTS: &[&str] = &[
        "python",
        " ",
        "(",
        ")",
        ") S 1 2 3 (",
        "\n",
        "日本",
        "🙂",
        "a b",
        "))",
        "((",
        "1 2 3 4 5 6 7 8 9 10 11 12 13",
        "\t",
        "-",
    ];
    (0..rng.below(8)).map(|_| *rng.pick(PARTS)).collect()
}

#[test]
fn stat_parsers_survive_any_comm() {
    let mut rng = Rng::new(0x5747);
    for _ in 0..20_000 {
        let comm = evil_comm(&mut rng);
        let (u, s, st) = (rng.u64_edge(), rng.u64_edge(), rng.u64_edge());
        let line = stat_line(&comm, u, s, st);
        assert_eq!(parse_stat_ticks(&line), u.checked_add(s), "{line:?}");
        assert_eq!(parse_stat_starttime(&line), Some(st), "{line:?}");
        // Field 4 (ppid) is encoded as 4*7 by `stat_line`.
        assert_eq!(parse_stat_ppid(&line), Some(28), "{line:?}");
    }
}

#[test]
fn proc_parsers_never_panic_on_garbage() {
    let mut rng = Rng::new(0xBAD5);
    let real_stat = stat_line("python3", 120, 30, 9000);
    for _ in 0..20_000 {
        let t = if rng.chance(2) {
            rng.text(80)
        } else {
            rng.mutate(&real_stat)
        };
        let _ = parse_stat_ticks(&t);
        let _ = parse_stat_starttime(&t);
        let _ = parse_stat_ppid(&t);
        let _ = parse_statm_resident_pages(&t);
        let _ = parse_status_uid(&t);
        let _ = parse_passwd(&t);
        let _ = parse_btime(&t);
        let _ = parse_cgroup(&t);
        let _ = start_ms_from(rng.u64_edge(), rng.u64_edge(), rng.u64_edge());
    }
}

/// A cgroup path segment may legally contain ':' (`mkdir 'a:b'` works in cgroupfs).
/// Taking "everything after the LAST colon" as the path cut such a line short and
/// lost a container id that sits before the colon.
#[test]
fn cgroup_path_with_a_colon_keeps_the_container() {
    let id = "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d";
    let v2 = format!("0::/system.slice/docker-{id}.scope/job:42\n");
    assert_eq!(parse_cgroup(&v2).as_deref(), Some("docker:1a2b3c4d5e6f"));
    let v1 = format!("12:pids:/docker-{id}.scope/x:y\n");
    assert_eq!(parse_cgroup(&v1).as_deref(), Some("docker:1a2b3c4d5e6f"));
}
