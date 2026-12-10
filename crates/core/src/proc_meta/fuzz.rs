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

#[test]
fn cmdline_parser_bounds_redacts_and_never_panics() {
    let mut rng = Rng::new(0xC0DE);
    for i in 0..5_000 {
        // NULs, invalid UTF-8, huge argv: all must be survivable.
        let mut raw = rng.bytes(if i % 50 == 0 { 200_000 } else { 300 });
        let secret = format!("S3CR3T{i:06}");
        if rng.chance(2) {
            raw.extend_from_slice(b"\0--hf-token=");
            raw.extend_from_slice(secret.as_bytes());
            raw.push(0);
        }
        match parse_cmdline(&raw) {
            None => assert!(
                String::from_utf8_lossy(&raw)
                    .chars()
                    .all(|c| c.is_whitespace() || c.is_control()),
                "{raw:?}"
            ),
            Some(out) => {
                assert!(out.chars().count() <= CMDLINE_MAX_CHARS + 1);
                assert!(!out.contains(&secret), "secret leaked: {out:?}");
                assert!(!out.contains('\0'));
            }
        }
    }
}

/// A corpus of real-world leak shapes. Every `LEAK…` marker must be gone from the
/// output; every `KEEP…` marker must survive (redaction is not allowed to eat the
/// whole command line to be safe).
#[test]
fn real_world_leak_corpus_is_redacted() {
    let cases: &[&str] = &[
        "curl -H Authorization: Bearer LEAK01 https://api.example.com/KEEP01",
        "curl -H Authorization:Bearer LEAK02 https://api.example.com",
        "curl -H X-Api-Key: LEAK03 https://api.example.com",
        "curl -H Cookie: LEAK04 https://example.com",
        "curl -u alice:LEAK05 https://example.com/KEEP05",
        "mysql -h db -u root -pLEAK06 KEEP06",
        "mysqldump -pLEAK07 KEEP07",
        "sshpass -pLEAK08 ssh host",
        "redis-cli -h cache -a LEAK09 KEEP09",
        "tool --key LEAK10 --epochs KEEP10",
        "tool --pass LEAK11",
        "tool --passphrase=LEAK12",
        "tool --cookie LEAK13",
        "tool --session-id=LEAK14",
        "tool --sig LEAK15",
        "tool --private-key-file LEAK16",
        "notify https://hooks.slack.com/services/T000/B000/LEAK17",
        "notify https://discord.com/api/webhooks/123/LEAK18",
        "notify https://acme.webhook.office.com/webhookb2/LEAK19",
        "fetch https://acct.blob.core.windows.net/c/f?sv=2020&sig=LEAK20&se=KEEP20",
        "fetch https://s3.amazonaws.com/b/k?X-Amz-Signature=LEAK21&X-Amz-Credential=LEAK22",
        "fetch https://example.com/cb?access_token=LEAK23&page=KEEP23",
        "git clone https://user:LEAK24@github.com/org/KEEP24",
        "psql postgresql://app:LEAK25@db:5432/KEEP25",
        "python serve.py --hf-token LEAK26 --model KEEP26",
        "env GITHUB_PAT=LEAK27 OPENAI_API_KEY=LEAK28 python KEEP28",
        "tool --jwt LEAK29",
        "tool --client-cert-password=LEAK30",
        "app Bearer LEAK31",
        // 0.3.0: bare vendor tokens, login/openssl/curl forms.
        "huggingface-cli login --token hf_LEAK32abcdefghijklmnopqrstu",
        "python dl.py hf_LEAK33abcdefghijklmnopqrstuvwx KEEP33",
        "git push https://ghp_LEAK34abcdefghijklmnopqrstuvwxyz0123@github.com/o/KEEP34",
        "tool ghp_LEAK35abcdefghijklmnopqrstuvwxyz0123 gho_LEAK36abcdefghijklmnopqrstuv",
        "tool github_pat_11LEAK37ABCDEFGHIJ_abcdefghijklmnopqrstuvwxyz",
        "env OPENAI=sk-LEAK38abcdefghijklmnopqrstuvwxyz python KEEP38",
        "claude -k sk-ant-api03-LEAK39abcdefghijklmnopqrstuvwxyz",
        "slackcat xoxb-1234-LEAK40abcdef",
        "slackcat xoxp-1234-LEAK41abcdef xoxa-2-LEAK42abcdef",
        "glab --header=X:glpat-LEAK44abcdefghijklmnop",
        "docker login -u me -p LEAK45 registry.example.com/KEEP45",
        "podman login --username me -pLEAK46 quay.io",
        "nerdctl login -p LEAK47 ghcr.io",
        "openssl enc -aes-256-cbc -k LEAK48 -in KEEP48",
        "openssl enc -aes-256-cbc -K LEAK49 -iv KEEP49",
        "openssl rsa -passin pass:LEAK50 -in KEEP50",
        "openssl pkcs12 -pass pass:LEAK51",
        "curl -ualice:LEAK52 https://example.com/KEEP52",
        "curl --user alice:LEAK53 https://example.com",
        "curl --user=alice:LEAK54 https://example.com",
        "curl --proxy-user bob:LEAK55 -U bob:LEAK56 https://x.example",
        "wget https://alice:LEAK57@example.com/KEEP57",
        "rsync rsync://bob:LEAK58@host/KEEP58",
        // Cycle-1 grading: vendor tokens and positional secrets that used to leak.
        concat!("wandb login 0123456789abcdef0123", "456789abcdef0123LEAK"),
        "wandb login --relogin LEAK60 ",
        concat!(
            "python train.py --wandb 0123456789abcdef0123",
            "456789abcdef01234567 --epochs KEEP61"
        ),
        "app --maps AIzaSyLEAK62abcdefghijklmnopqrstuvwxyz0 KEEP62",
        "pay sk_live_LEAK63abcdefghijkl KEEP63",
        "pay rk_live_LEAK64abcdefghijkl sk_test_LEAK65abcdefghijkl",
        "groq gsk_LEAK66abcdefghijklmnopqrstu",
        "publish npm_LEAK67abcdefghijklmnopqrstuvwxyz0123",
        "twine upload -u __token__ pypi-AgEIcHlwaS5vcmcLEAK68abcdefgh dist/KEEP68",
        "replicate-run r8_LEAK69abcdefghijklmnopqrs",
        "api eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyLEAK70.sigLEAK70abcdef KEEP70",
        "aws configure set aws_secret_access_key LEAK71",
        "az login -u me -p LEAK72 --tenant KEEP72",
        "gh secret set GITHUB_TOKEN LEAK73",
        "slack xoxe-1-LEAK74abcdef xoxs-1-LEAK75abcdef",
    ];
    for c in cases {
        let raw = c.replace(' ', "\0");
        let out = parse_cmdline(raw.as_bytes()).unwrap();
        assert!(!out.contains("LEAK"), "leaked: {c:?} -> {out:?}");
        for keep in c.split(' ').filter(|w| w.contains("KEEP")) {
            let marker = &keep[keep.find("KEEP").unwrap()..][..6];
            assert!(
                out.contains(marker),
                "over-redacted {marker}: {c:?} -> {out:?}"
            );
        }
    }
    // An AWS access key id carries no "LEAK" marker room (exactly 16 [A-Z0-9]).
    assert_eq!(
        parse_cmdline(b"aws-shim\0AKIAIOSFODNN7EXAMPLE\0KEEP").as_deref(),
        Some("aws-shim AKIA*** KEEP")
    );
    // Ports stay readable outside `login`; prefixes alone or short are not tokens.
    for keep in [
        "docker run -p 8080:80 nginx",
        "podman run -p 5432:5432 postgres",
        "pip install sk-learn hf_transfer",
        "python run.py --task-name sk-small --hf_home /data",
        "python run.py --run-name mask-abcdefghijklmnopqrstuvwxyz",
        "echo AKIA is an AWS prefix",
        "ls xoxb-short",
        "curl --user-agent Mozilla/5.0 https://example.com",
        // Positional words that merely CONTAIN a hint, and git ids, stay readable.
        "python -m torchvision keypoint_rcnn config.yaml",
        "git checkout 0123456789abcdef0123456789abcdef01234567",
        "npm_config_cache /tmp/npm",
        "az vm create -p 22",
    ] {
        let raw = keep.replace(' ', "\0");
        assert_eq!(
            parse_cmdline(raw.as_bytes()).as_deref(),
            Some(keep),
            "{keep}"
        );
    }
    // A W&B key has no room for a marker: it is exactly 40 hex digits.
    assert_eq!(
        parse_cmdline(
            concat!(
                "python\0train.py\0--wandb\0",
                "0123456789abcdef0123",
                "456789abcdef01234567"
            )
            .as_bytes()
        )
        .as_deref(),
        Some("python train.py --wandb ***")
    );
    // The prefix survives so the reader knows what kind of credential sat there.
    assert_eq!(
        parse_cmdline(b"dl\0hf_abcdefghijklmnopqrstuvwxyz\0").as_deref(),
        Some("dl hf_***")
    );
    assert_eq!(
        parse_cmdline(b"curl\0--user=alice:pw\0x").as_deref(),
        Some("curl --user=*** x")
    );
    // Ordinary ML command lines stay readable — `--sigma` is not `--sig`.
    assert_eq!(
        parse_cmdline(b"python\0train.py\0--sigma\x000.5\0--epochs\x0090\0--lr\x003e-4").as_deref(),
        Some("python train.py --sigma 0.5 --epochs 90 --lr 3e-4")
    );
}

/// setproctitle-style command lines (the whole line rewritten into argv[0], space-
/// separated — gunicorn, celery, Ray) used to bypass redaction entirely, and their
/// "basename" was cut at the last '/' of a later argument.
#[test]
fn setproctitle_cmdline_is_redacted_and_basenamed() {
    let raw = b"/usr/bin/python3 serve.py --model /models/llama --api-key=sk-live-123 \
                    --password hunter2\0\0\0";
    let out = parse_cmdline(raw).unwrap();
    assert_eq!(
        out,
        "python3 serve.py --model /models/llama --api-key=*** --password ***"
    );
    // argv0 alone carrying a secret-shaped KEY=value is redacted too.
    assert_eq!(
        parse_cmdline(b"\0--hf-token=abc\0").as_deref(),
        Some("--hf-token=***")
    );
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
