//! Shared Linux per-process metadata helpers used across every Linux backend.
//!
//! GPU drivers tell us *which* PIDs are touching the GPU and how much VRAM they hold; the
//! rest of a process's identity lives in `/proc`. These helpers turn that into two columns
//! the story feed leans on:
//! - **CPU %** ([`CpuTracker`]): a GPU at 3% with python pinning a CPU core is the classic
//!   dataloader-bound fingerprint — the GPU is starved, not idle.
//! - **container identity** ([`container_of`]): "the run is `docker:1a2b3c4d5e6f`" is what a
//!   cluster operator actually needs to find the offending pod.
//!
//! Per the domain rules in CLAUDE.md every value is `Option` and absence is normal: a PID
//! can exit between the GPU listing it and us reading `/proc`, `/proc/<pid>` may be a foreign
//! user's process we cannot read, and corrupt/racy reads must yield `None`, never a panic or
//! a fabricated number. The parsers are split out as pure functions so they unit-test
//! without a `/proc` at all.

use std::collections::HashMap;
use std::time::Instant;

/// `USER_HZ` — the kernel reports `/proc/<pid>/stat` CPU times in clock ticks, and this is
/// the divisor to seconds. It is configurable in theory (`CONFIG_HZ`) but `sysconf(_SC_CLK_TCK)`
/// returns 100 on every Linux arch/distro gpuviewer supports, and there is no syscall-free
/// way to read it; hard-coding 100 keeps the core crate dependency-free and is correct on the
/// targets we ship. (If a wrong-HZ kernel ever surfaces, the clamp below still bounds the lie.)
const USER_HZ: f64 = 100.0;

/// CPU % is reported relative to one core (100.0 = one full core saturated), so a 64-core box
/// could legitimately read 6400. Anything past that is a clock-skew / counter-reset artifact,
/// not a real measurement — clamp to it rather than emit a nonsense spike into the chart.
const CPU_PCT_MAX: f32 = 6400.0;

/// Parse a container runtime out of `/proc/<pid>/cgroup` content. Pure so it tests against
/// captured cgroup strings — no `/proc` required.
///
/// cgroup v2 puts the whole hierarchy on one `0::<path>` line; v1 has many `id:ctrl:path`
/// lines. We scan every line's path for a runtime's signature scope/dir name, because the
/// signature can sit at any depth (systemd slices nest it under `system.slice`, kubelet under
/// `kubepods.slice/kubepods-besteffort.slice/...`). The first runtime we recognize wins.
///
/// Returns a short, stable label (`docker:<12 hex>`, `k8s:<12>`, `podman:<12>`, `lxc:<name>`)
/// or `None` for a host process. We deliberately do NOT invent an id when none is parseable
/// (bare `kubepods` with no pod id → `k8s:?`): a truncated id presented as exact would be a
/// quiet lie, and matching the wrong pod is worse than admitting we only know "some pod".
pub fn parse_cgroup(content: &str) -> Option<String> {
    for line in content.lines() {
        // v1 lines are `hierarchy-id:controllers:path`; v2 is `0::path`. In both, the path is
        // everything after the SECOND colon. (Not "after the last colon": a cgroup directory
        // name may itself contain ':' — `mkdir 'job:42'` is legal in cgroupfs — and cutting
        // there lost a container id that sits earlier in the path.)
        let path = line.splitn(3, ':').nth(2).unwrap_or(line);

        for seg in path.split('/') {
            if let Some(label) = recognize_segment(seg) {
                return Some(label);
            }
        }

        // `lxc/<name>` (cgroupfs driver) and `lxc.payload.<name>` (newer LXC) both name the
        // container in a segment rather than an opaque id; surface the human name as-is.
        if let Some(name) = lxc_name(path) {
            return Some(format!("lxc:{name}"));
        }

        // kubepods anywhere in the path means k8s even when no recognizable container id
        // scope is present (e.g. the pod-level slice). Last resort so a more specific
        // crio/containerd id above is preferred.
        if path.split('/').any(|s| s.starts_with("kubepods")) {
            return Some("k8s:?".into());
        }
    }
    None
}

/// Match a single path segment against the known systemd-scope shapes. The id inside a scope
/// is a 64-hex container id (or a `cri-containerd-<id>` / `crio-<id>` variant); we keep the
/// first 12 hex — the same short form `docker ps` shows — so labels are comparable by eye.
fn recognize_segment(seg: &str) -> Option<String> {
    // Strip the `.scope` / `.service` systemd suffix once; the runtime prefix is what matters.
    let body = seg.strip_suffix(".scope").unwrap_or(seg);

    // Order matters: `cri-containerd-` must be tested before a bare `containerd` check, and
    // both before the generic forms, so the most specific runtime label wins.
    if let Some(id) = body.strip_prefix("docker-") {
        return short_hex(id).map(|h| format!("docker:{h}"));
    }
    if let Some(id) = body.strip_prefix("cri-containerd-") {
        return short_hex(id).map(|h| format!("k8s:{h}"));
    }
    if let Some(id) = body.strip_prefix("crio-") {
        return short_hex(id).map(|h| format!("k8s:{h}"));
    }
    if let Some(id) = body.strip_prefix("containerd-") {
        return short_hex(id).map(|h| format!("k8s:{h}"));
    }
    if let Some(id) = body.strip_prefix("libpod-") {
        return short_hex(id).map(|h| format!("podman:{h}"));
    }
    None
}

/// The container name for the two LXC path layouts, or `None`. We only treat a segment as the
/// name when its predecessor is the `lxc` / `lxc.payload` marker, so an unrelated dir literally
/// called `lxc-foo` elsewhere in the path does not get mistaken for a container.
fn lxc_name(path: &str) -> Option<&str> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        // `lxc/<name>`: the marker is its own segment.
        if *seg == "lxc" {
            if let Some(name) = segs.get(i + 1) {
                return non_empty(name);
            }
        }
        // `lxc.payload.<name>`: the name is glued onto the marker in one segment.
        if let Some(name) = seg.strip_prefix("lxc.payload.") {
            return non_empty(name);
        }
    }
    None
}

/// First 12 chars of a string that is entirely lowercase/uppercase hex of length ≥ 12.
/// Rejecting non-hex and too-short ids is what keeps `docker-<not an id>.scope` from
/// producing a confident-looking but fake `docker:` label.
fn short_hex(id: &str) -> Option<String> {
    if id.len() >= 12 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(id[..12].to_ascii_lowercase())
    } else {
        None
    }
}

fn non_empty(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

/// Container identity for a live PID by reading `/proc/<pid>/cgroup`. Any IO error (PID gone,
/// foreign user, no procfs) reads as "host / unknown" → `None`; this never fails.
pub fn container_of(pid: u32) -> Option<String> {
    let content = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    parse_cgroup(&content)
}

/// The command line of a live PID from `/proc/<pid>/cmdline`, via [`parse_cmdline`]. Any
/// IO error (PID gone, another user's process under `hidepid`, no procfs) → `None`.
pub fn cmdline_of(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    parse_cmdline(&raw)
}

/// Whether `/proc/<pid>/fd/<n>` (`link`) may be a DRM device fd, i.e. its target is a
/// path under `/dev/`. The per-tick client walk (AMD and Intel) used to read EVERY fd's
/// fdinfo, which the kernel formats on each read: on a desktop with ~600 processes that
/// was ~35 ms of CPU per tick (docs/performance.md). A readlink first skips sockets,
/// pipes, anon inodes and regular files. A link that cannot be read (another user's
/// process, an fd closed mid-scan, a fixture tree without `fd/` links) answers `true`, so
/// the fdinfo read decides exactly as before — this only ever skips provable non-devices.
pub fn fd_may_be_drm(link: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    match std::fs::read_link(link) {
        Ok(target) => target.as_os_str().as_bytes().starts_with(b"/dev/"),
        Err(_) => true,
    }
}

/// Longest command line kept, in chars. The table truncates anyway; this bounds what a
/// `--json` consumer and the history db carry for a process with a 100 KB argv.
pub const CMDLINE_MAX_CHARS: usize = 240;

/// Argument-name fragments whose VALUE is redacted ("--hf-token=…", "--password …",
/// "AWS_SECRET_ACCESS_KEY=…", "--key …", "--cookie …"). Deliberately broad: redacting a
/// harmless `--keyframe-interval` costs a little readability, while leaking a token into
/// a recording someone later exports is the kind of mistake a tool earns distrust for.
const SECRET_HINTS: &[&str] = &[
    "token",
    "secret",
    "pass",
    "pwd",
    "key",
    "auth",
    "credential",
    "private",
    "bearer",
    "cookie",
    "session",
    "signature",
    "cert",
    "jwt",
];

/// Whole name SEGMENTS (split on `-`, `_`, `.`) that mark a secret but are too short to
/// match as substrings without redacting half of every ML command line (`--sigma` must
/// stay readable; `--sig`, `sig=` and `GITHUB_PAT=` are signatures and tokens).
const SECRET_NAMES: &[&str] = &["sig", "pw", "pat", "sas", "otp", "pin"];

/// HTTP auth schemes: the word AFTER one of these is a credential (`Bearer eyJ…`,
/// `-H "Authorization: Basic dXNlcjpwYXNz"`, `Token abc`).
const AUTH_SCHEMES: &[&str] = &["bearer", "basic", "token", "digest", "apikey"];

/// Programs whose short password flag takes an ATTACHED value (`mysql -pHUNTER2`,
/// `sshpass -pHUNTER2`) or a separate one (`redis-cli -a HUNTER2`). `(program, flag,
/// attached)`: with `attached`, `-pVALUE` is redacted to `-p***`; a bare flag always
/// redacts the next word.
const SHORT_PASSWORD_FLAGS: &[(&str, &str, bool)] = &[
    ("mysql", "-p", true),
    ("mysqldump", "-p", true),
    ("mysqladmin", "-p", true),
    ("mysqlimport", "-p", true),
    ("mysqlshow", "-p", true),
    ("mariadb", "-p", true),
    ("mariadb-dump", "-p", true),
    ("sshpass", "-p", true),
    ("redis-cli", "-a", false),
    ("valkey-cli", "-a", false),
    ("smbclient", "-U", false),
    // curl's `-u`/`-U` take `user:password`; attached (`-ualice:pw`) is valid curl.
    ("curl", "-u", true),
    ("curl", "-U", true),
    ("curl", "--user", false),
    ("curl", "--proxy-user", false),
    ("wget", "--password", false),
    // openssl: `-k PASS` / `-K HEXKEY` (enc); `-pass`/`-passin`/`-passout` are already
    // caught by the "pass" hint.
    ("openssl", "-k", false),
    ("openssl", "-K", false),
];

/// Container CLIs whose `-p` is a PASSWORD only under `login` (`docker login -u me -p
/// PASS`); everywhere else `-p` publishes a port (`docker run -p 8080:80`) and stays.
const LOGIN_CLIS: &[&str] = &["docker", "podman", "nerdctl", "buildah", "skopeo", "helm"];

/// Vendor token prefixes recognised ANYWHERE in a word, with the minimum length of the
/// `[A-Za-z0-9_-]` run that must follow before it counts as a token: a bare
/// `hf_…`/`ghp_…`/`sk-…` pasted as a positional argument has no secret-looking flag in
/// front of it. The prefix stays (it says what kind of credential was there); the rest
/// becomes `***`. The minimums keep ordinary words readable: `sk-learn`, `hf_hub`,
/// `AKIA` in prose. Longest prefixes first (`sk-ant-` before `sk-`). `AKIA` (an AWS
/// access key id) must be followed by exactly 16 upper-case letters/digits.
const VENDOR_TOKENS: &[(&str, usize)] = &[
    ("github_pat_", 20),
    ("sk-ant-", 20),
    ("sk-proj-", 20),
    ("sk-", 20),
    ("hf_", 20),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("glpat-", 20),
    ("xoxb-", 10),
    ("xoxa-", 10),
    ("xoxp-", 10),
    ("xapp-", 10),
    ("AKIA", 16),
];

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// The `(prefix len, run len)` of a [`VENDOR_TOKENS`] token starting at `rest`, if any.
fn vendor_token_at(rest: &str) -> Option<(usize, usize)> {
    VENDOR_TOKENS.iter().find_map(|(prefix, min)| {
        let tail = rest.strip_prefix(prefix)?;
        let run = tail.find(|c: char| !token_char(c)).unwrap_or(tail.len());
        let ok = if *prefix == "AKIA" {
            run == 16
                && tail[..run]
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        } else {
            run >= *min
        };
        ok.then_some((prefix.len(), run))
    })
}

/// Redact every [`VENDOR_TOKENS`] token inside `word`, keeping its prefix. A prefix only
/// counts at a token boundary — word start or after a non-token char (`=`, `:`, `/`,
/// `@`) — so the `sk-` inside `task-…` is not a token. `None` when nothing changed.
fn redact_vendor_tokens(word: &str) -> Option<String> {
    let mut out = String::with_capacity(word.len());
    let mut changed = false;
    let mut prev_is_token_char = false;
    let mut rest = word;
    while let Some(c) = rest.chars().next() {
        if !prev_is_token_char {
            if let Some((plen, run)) = vendor_token_at(rest) {
                out.push_str(&rest[..plen]);
                out.push_str("***");
                rest = &rest[plen + run..];
                changed = true;
                prev_is_token_char = true;
                continue;
            }
        }
        out.push(c);
        prev_is_token_char = token_char(c);
        rest = &rest[c.len_utf8()..];
    }
    changed.then_some(out)
}

/// Hosts whose URL PATH is itself the credential: anyone holding a Slack/Discord/Teams
/// webhook URL can post as it. The path is replaced, the host kept for context.
const WEBHOOK_HOSTS: &[&str] = &[
    "hooks.slack.com",
    "discord.com",
    "discordapp.com",
    "canary.discord.com",
    "ptb.discord.com",
    "outlook.office.com",
    "webhook.office.com",
    "hooks.zapier.com",
    "maker.ifttt.com",
    "api.telegram.org",
];

fn looks_secret(name: &str) -> bool {
    let n = name
        .trim_start_matches('-')
        .trim_end_matches(':')
        .to_ascii_lowercase();
    SECRET_HINTS.iter().any(|h| n.contains(h))
        || n.split(['-', '_', '.'])
            .any(|seg| SECRET_NAMES.contains(&seg))
}

fn is_auth_scheme(word: &str) -> bool {
    AUTH_SCHEMES.contains(&word.to_ascii_lowercase().as_str())
}

/// Redact a URL's secrets: `user:pass@` userinfo, the whole path on a webhook host, and
/// the value of any secret-looking query parameter (`?token=…`, `&sig=…`,
/// `X-Amz-Signature=…`). Returns `None` when the word is not a URL.
fn redact_url(word: &str) -> Option<String> {
    let (scheme, rest) = word.split_once("://")?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let (userinfo, host) = match authority.rsplit_once('@') {
        Some((_, h)) => ("***@", h),
        None => ("", authority),
    };
    let host_lc = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    let is_webhook = WEBHOOK_HOSTS
        .iter()
        .any(|w| host_lc == *w || host_lc.ends_with(&format!(".{w}")));
    let path = if is_webhook && !path.is_empty() {
        "/***".to_string()
    } else if let Some((p, query)) = path.split_once('?') {
        let q: Vec<String> = query
            .split('&')
            .map(|kv| match kv.split_once('=') {
                Some((k, _)) if looks_secret(k) => format!("{k}=***"),
                _ => kv.to_string(),
            })
            .collect();
        format!("{p}?{}", q.join("&"))
    } else {
        path.to_string()
    };
    Some(format!("{scheme}://{userinfo}{host}{path}"))
}

/// Turn a raw NUL-separated `/proc/<pid>/cmdline` into a display string: argv0 reduced
/// to its basename and secrets redacted to `***`, length capped. `None` for an empty
/// command line (kernel threads, zombies).
///
/// What is redacted (the documented patterns — a heuristic, so `export` additionally
/// drops command lines by default):
/// - the value of a flag or `KEY=value` whose name contains a [`SECRET_HINTS`] fragment
///   or is a [`SECRET_NAMES`] word (`--hf-token=…`, `--password …`, `--key …`,
///   `AWS_SECRET_ACCESS_KEY=…`, `sig=…`), including `Name: value` header words;
/// - the word after an HTTP auth scheme (`Authorization: Bearer …`, `Basic …`);
/// - tool-specific password flags ([`SHORT_PASSWORD_FLAGS`]: `mysql -pPASS`,
///   `redis-cli -a PASS`, `curl -u user:pass` / `--user user:pass`, `openssl -k PASS`;
///   `-p PASS` of `docker`/`podman`/`nerdctl`… only under `login` — elsewhere `-p` is a
///   port);
/// - bare vendor tokens anywhere in a word ([`VENDOR_TOKENS`]: `hf_…`, `ghp_…`/`gho_…`,
///   `github_pat_…`, `sk-…`/`sk-ant-…`, `xox[abp]-…`, `AKIA…`, `glpat-…`), prefix kept;
/// - URL userinfo (`scheme://user:pass@host`), secret-looking query parameters, and the
///   whole path of a webhook URL ([`WEBHOOK_HOSTS`]).
pub fn parse_cmdline(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    // Every argv element is split into whitespace-separated words. A process that
    // rewrites its title (setproctitle: gunicorn, celery, Ray workers, postgres) leaves
    // its WHOLE command line in argv[0] as one space-separated string — taken as one
    // opaque "program name", it skipped redaction entirely (`--api-key=…` leaked into the
    // recording and exports) and its "basename" was cut at the last '/' of some later
    // argument. Words are joined with single spaces below anyway, so splitting changes
    // nothing for an ordinary argv except collapsing tabs/newlines that would break a row.
    let mut args: Vec<String> = text
        .split('\0')
        .flat_map(|a| a.split(|c: char| c.is_whitespace() || c.is_control()))
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .collect();
    if args.is_empty() {
        return None;
    }
    if let Some(base) = args[0].rsplit('/').next() {
        args[0] = base.to_string();
    }
    let prog = args[0].to_ascii_lowercase();
    let mut short_flags: Vec<(&str, bool)> = SHORT_PASSWORD_FLAGS
        .iter()
        .filter(|(p, _, _)| prog == *p)
        .map(|(_, f, attached)| (*f, *attached))
        .collect();
    if LOGIN_CLIS.contains(&prog.as_str()) && args.iter().skip(1).any(|a| a == "login") {
        short_flags.push(("-p", true));
    }
    let mut redact_next = false;
    // The program word is checked too: a secret-shaped `KEY=value` is redacted wherever
    // it sits (a real program is never named `token=…`).
    for i in 0..args.len() {
        let a = args[i].clone();
        if redact_next {
            redact_next = false;
            // `Authorization: Bearer xyz` — the header name armed the redaction, but the
            // next word is the scheme; keep the scheme readable and redact the credential.
            if is_auth_scheme(&a) {
                redact_next = true;
            } else {
                args[i] = "***".into();
            }
            continue;
        }
        if i > 0 {
            if let Some((flag, attached)) = short_flags.iter().find(|(f, _)| a.starts_with(f)) {
                if a == *flag {
                    redact_next = true;
                    continue;
                }
                if *attached {
                    args[i] = format!("{flag}***");
                    continue;
                }
                // Long-flag `--user=alice:pw` form.
                if flag.starts_with("--") && a[flag.len()..].starts_with('=') {
                    args[i] = format!("{flag}=***");
                    continue;
                }
            }
        }
        if is_auth_scheme(&a) && i + 1 < args.len() {
            redact_next = true;
            continue;
        }
        if let Some(url) = redact_url(&a) {
            args[i] = url;
            continue;
        }
        if let Some((k, _)) = a.split_once('=') {
            if looks_secret(k) {
                args[i] = format!("{k}=***");
                continue;
            }
        } else if a.starts_with('-') && looks_secret(&a) {
            redact_next = true;
            continue;
        } else if i > 0 && a.ends_with(':') && looks_secret(&a) {
            // A header word: `Authorization: …`, `X-Api-Key: …`, `Cookie: …`.
            redact_next = true;
            continue;
        } else if let Some((k, v)) = a.split_once(':') {
            // `Authorization:Bearer` glued, or `X-Api-Key:abc`.
            if i > 0 && !v.is_empty() && !k.contains('/') && looks_secret(k) {
                if is_auth_scheme(v) {
                    args[i] = format!("{k}:{v}");
                    redact_next = true;
                } else {
                    args[i] = format!("{k}:***");
                }
                continue;
            }
        }
    }
    // Last pass: bare vendor tokens wherever they survived (a positional `hf_…`, an
    // `OPENAI=sk-…` whose name gave no hint, a token inside a header value).
    for a in &mut args {
        if let Some(r) = redact_vendor_tokens(a) {
            *a = r;
        }
    }
    let joined = args.join(" ");
    Some(if joined.chars().count() > CMDLINE_MAX_CHARS {
        let cut: String = joined.chars().take(CMDLINE_MAX_CHARS).collect();
        format!("{cut}…")
    } else {
        joined
    })
}

// ---- process identity: owning user + OS-recorded start time -----------------------------

/// The EFFECTIVE uid from `/proc/<pid>/status` (`Uid:\treal\teffective\tsaved\tfs`) — the
/// identity `ps`'s USER column shows, and the one access checks use. `None` when the line
/// is missing or malformed.
pub fn parse_status_uid(status: &str) -> Option<u32> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// uid → user name from `/etc/passwd` content (`name:pw:uid:gid:gecos:home:shell`).
/// Comments, blank lines, NIS `+`/`-` include lines and malformed rows are skipped; when a
/// uid appears twice the FIRST row wins, as `getpwuid` resolves it. Users that live only in
/// LDAP/SSSD are not in the file and resolve to nothing — the caller reports `None`, never
/// a guessed name.
pub fn parse_passwd(content: &str) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with('+')
            || line.starts_with('-')
        {
            continue;
        }
        let mut f = line.split(':');
        let (Some(name), Some(_pw), Some(uid)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let Ok(uid) = uid.parse::<u32>() else {
            continue;
        };
        if !name.is_empty() {
            out.entry(uid).or_insert_with(|| name.to_string());
        }
    }
    out
}

/// `starttime` (stat field 22): clock ticks after boot at which the process started. Same
/// comm-with-parens trap as [`parse_stat_ticks`], same fix — field-count the tail after the
/// LAST `)`, where field 22 is tail position 19 (the tail begins at field 3, `state`).
pub fn parse_stat_starttime(stat: &str) -> Option<u64> {
    let tail = stat.rsplit_once(')')?.1;
    tail.split_whitespace().nth(19)?.parse().ok()
}

/// `ppid` (stat field 4): the parent process id — tail position 1 after the LAST `)`
/// (same comm-with-parens trap as [`parse_stat_ticks`]).
pub fn parse_stat_ppid(stat: &str) -> Option<u32> {
    let tail = stat.rsplit_once(')')?.1;
    tail.split_whitespace().nth(1)?.parse().ok()
}

/// Resident pages (the 2nd field) from `/proc/<pid>/statm`.
pub fn parse_statm_resident_pages(statm: &str) -> Option<u64> {
    statm.split_whitespace().nth(1)?.parse().ok()
}

/// `sysconf(_SC_PAGESIZE)`, `None` if the call fails — statm counts pages, and a resident
/// size is never computed against a made-up page size.
pub fn page_size() -> Option<u64> {
    // Miri cannot interpret sysconf: there the call "fails" (the documented None path).
    if cfg!(miri) {
        return None;
    }
    // SAFETY: sysconf takes no pointers and has no preconditions.
    let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (v > 0).then_some(v as u64)
}

/// `(ppid, host resident bytes)` for a live pid — the process-tree edge and nvtop's
/// HOST MEM column. Either is `None` when its file is unreadable (the pid exited, another
/// user's process under `hidepid`). Host memory is the process's CPU-side RSS, never GPU
/// memory.
pub fn host_of(pid: u32) -> (Option<u32>, Option<u64>) {
    let ppid = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .as_deref()
        .and_then(parse_stat_ppid);
    let rss = std::fs::read_to_string(format!("/proc/{pid}/statm"))
        .ok()
        .as_deref()
        .and_then(parse_statm_resident_pages)
        .zip(page_size())
        .and_then(|(pages, ps)| pages.checked_mul(ps));
    (ppid, rss)
}

/// Boot time, unix SECONDS, from `/proc/stat`'s `btime` line.
pub fn parse_btime(proc_stat: &str) -> Option<u64> {
    proc_stat
        .lines()
        .find_map(|l| l.strip_prefix("btime"))?
        .trim()
        .parse()
        .ok()
}

/// Wall-clock start, unix ms: boot time + starttime ticks / CLK_TCK. Overflow-checked
/// (a corrupt stat must not wrap into a plausible-looking date); a zero tick rate is no
/// rate at all → `None`.
pub fn start_ms_from(starttime_ticks: u64, btime_s: u64, clk_tck: u64) -> Option<u64> {
    if clk_tck == 0 {
        return None;
    }
    let since_boot_ms = starttime_ticks.checked_mul(1000)? / clk_tck;
    btime_s.checked_mul(1000)?.checked_add(since_boot_ms)
}

/// `sysconf(_SC_CLK_TCK)` — the unit of `/proc/<pid>/stat` times. `None` if the call
/// fails (returns ≤ 0), so a start time is never computed against a made-up rate.
pub fn clk_tck() -> Option<u64> {
    // Miri cannot interpret sysconf: there the call "fails" (the documented None path).
    if cfg!(miri) {
        return None;
    }
    // SAFETY: sysconf takes no pointers and has no preconditions.
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (v > 0).then_some(v as u64)
}

/// How long an unresolved uid waits before `/etc/passwd` is re-read: a user added while
/// gpuviewer runs resolves within a minute, and a uid that is genuinely not in the file
/// (LDAP/SSSD) does not cost a file read per process per tick.
const PASSWD_RELOAD_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Per-PID identity cache: what [`ProcIdentity::lookup`] read last time, keyed by the
/// process's start tick so a recycled PID never inherits its predecessor's owner.
struct PidIdentity {
    starttime: u64,
    uid: Option<u32>,
}

/// Resolves a GPU process's owning user and its OS-recorded start time (`ProcessSample`'s
/// `user`/`start_ms`). Stateful only as a cache: the passwd map, the boot time (constant
/// for a boot — read once), and per-PID uids. Every path derives from `root` so the whole
/// thing runs against a fixture tree; production is `new()` = the live `/`.
///
/// `start_ms` is the kernel's own record of when the process started — never when
/// gpuviewer first saw it — so a process older than the session is never implied to have
/// started with it. Any unreadable piece is `None` for that field only.
pub struct ProcIdentity {
    root: std::path::PathBuf,
    clk_tck: Option<u64>,
    btime_s: Option<u64>,
    users: HashMap<u32, String>,
    users_loaded_at: Option<Instant>,
    per_pid: HashMap<u32, PidIdentity>,
}

impl Default for ProcIdentity {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcIdentity {
    /// The live system: `/proc`, `/etc/passwd`, and this kernel's CLK_TCK.
    pub fn new() -> Self {
        Self::with_root("/", clk_tck())
    }

    /// Fixture entry point: `{root}/proc/...` and `{root}/etc/passwd`, with an explicit
    /// tick rate (`None` = unknown, which leaves every `start_ms` `None`).
    pub fn with_root(root: impl Into<std::path::PathBuf>, clk_tck: Option<u64>) -> Self {
        let root = root.into();
        let btime_s = std::fs::read_to_string(root.join("proc/stat"))
            .ok()
            .as_deref()
            .and_then(parse_btime);
        Self {
            root,
            clk_tck,
            btime_s,
            users: HashMap::new(),
            users_loaded_at: None,
            per_pid: HashMap::new(),
        }
    }

    /// `(user, start_ms)` for a live PID. A PID whose stat is unreadable (exited, hidden
    /// by `hidepid`) yields `(None, None)` and forgets any cached identity.
    pub fn lookup(&mut self, pid: u32) -> (Option<String>, Option<u64>) {
        let proc_dir = self.root.join(format!("proc/{pid}"));
        let Some(starttime) = std::fs::read_to_string(proc_dir.join("stat"))
            .ok()
            .as_deref()
            .and_then(parse_stat_starttime)
        else {
            self.per_pid.remove(&pid);
            return (None, None);
        };
        let start_ms = self
            .btime_s
            .zip(self.clk_tck)
            .and_then(|(b, hz)| start_ms_from(starttime, b, hz));

        let uid = match self.per_pid.get(&pid) {
            Some(c) if c.starttime == starttime => c.uid,
            _ => {
                let uid = std::fs::read_to_string(proc_dir.join("status"))
                    .ok()
                    .as_deref()
                    .and_then(parse_status_uid);
                self.per_pid.insert(pid, PidIdentity { starttime, uid });
                uid
            }
        };
        (uid.and_then(|u| self.user_name(u)), start_ms)
    }

    /// uid → name through the cached passwd map, re-reading the file at most once per
    /// [`PASSWD_RELOAD_AFTER`] when the uid is unknown.
    fn user_name(&mut self, uid: u32) -> Option<String> {
        if let Some(n) = self.users.get(&uid) {
            return Some(n.clone());
        }
        let stale = self
            .users_loaded_at
            .is_none_or(|t| t.elapsed() >= PASSWD_RELOAD_AFTER);
        if stale {
            self.users = std::fs::read_to_string(self.root.join("etc/passwd"))
                .map(|c| parse_passwd(&c))
                .unwrap_or_default();
            self.users_loaded_at = Some(Instant::now());
        }
        self.users.get(&uid).cloned()
    }

    /// Forget PIDs no longer present, so the cache does not grow over a long session.
    pub fn prune(&mut self, live_pids: &[u32]) {
        self.per_pid.retain(|pid, _| live_pids.contains(pid));
    }
}

/// Tracks per-PID CPU time across ticks to turn the kernel's *cumulative* counter into an
/// instantaneous rate. A single `/proc/<pid>/stat` read only gives total ticks consumed since
/// the process started; the rate is the delta between two reads over the wall time between them.
#[derive(Default)]
pub struct CpuTracker {
    /// pid → (cumulative utime+stime ticks, the instant we read them).
    seen: HashMap<u32, (u64, Instant)>,
}

impl CpuTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// CPU % (relative to one core) for `pid`, or `None`. The first sighting only establishes
    /// a baseline — there is no prior point to difference against — so it returns `None` by
    /// design rather than fabricating a since-boot average. Later sightings return the rate.
    /// A missing/unreadable stat (PID exited, foreign user) is a normal `None`.
    pub fn sample(&mut self, pid: u32) -> Option<f32> {
        let content = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ticks = parse_stat_ticks(&content)?;
        let now = Instant::now();

        let prev = self.seen.insert(pid, (ticks, now));
        let (prev_ticks, prev_instant) = prev?; // first sighting → baseline only, no rate yet

        // A counter that went backwards means pid reuse re-created the process between reads;
        // checked_sub yields None and we make no claim rather than report a wild value.
        let delta_ticks = ticks.checked_sub(prev_ticks)?;
        let elapsed = now.duration_since(prev_instant).as_secs_f64();
        if elapsed <= 0.0 {
            return None;
        }

        let pct = (delta_ticks as f64 / USER_HZ / elapsed * 100.0) as f32;
        Some(pct.clamp(0.0, CPU_PCT_MAX))
    }

    /// Drop bookkeeping for PIDs no longer present so the map does not grow without bound over
    /// a long-running session (a busy host churns through thousands of short-lived PIDs).
    pub fn prune(&mut self, live_pids: &[u32]) {
        self.seen.retain(|pid, _| live_pids.contains(pid));
    }
}

/// The per-PID caches a backend keeps across ticks ([`CpuTracker`] + [`ProcIdentity`]),
/// managed per REFRESH PASS rather than per device.
///
/// WHY: the caches are keyed by pid alone, but `refresh_processes` runs once per device.
/// Pruning to "the pids this device listed" inside each device's refresh made a
/// multi-GPU host's second device wipe the first device's pids every tick — so their
/// CPU% never got past its first-sighting baseline (always `None`) and `CpuSpillover`
/// could never fire. And a pid on two devices was sampled twice within microseconds, so
/// the second device got a near-zero-elapsed "rate" — a fabricated 0%.
///
/// The fix: a pass is one round of `refresh_processes` calls over the devices. A pass
/// ends when a device is refreshed a second time (the next tick has begun) — then, and
/// only then, the caches are pruned to the UNION of pids every device listed in the
/// finished pass. Within a pass each pid's CPU% is sampled once and the same value is
/// handed to every device that lists it. Self-contained: no trait or collector change.
pub struct PidCaches {
    cpu: CpuTracker,
    ident: ProcIdentity,
    pass_devs: std::collections::HashSet<crate::model::DeviceId>,
    pass_pids: std::collections::HashSet<u32>,
    pass_cpu: HashMap<u32, Option<f32>>,
}

impl Default for PidCaches {
    fn default() -> Self {
        Self::new()
    }
}

impl PidCaches {
    /// The live system (`/proc`, `/etc/passwd`).
    pub fn new() -> Self {
        Self::with_identity(ProcIdentity::new())
    }

    pub fn with_identity(ident: ProcIdentity) -> Self {
        Self {
            cpu: CpuTracker::new(),
            ident,
            pass_devs: Default::default(),
            pass_pids: Default::default(),
            pass_cpu: HashMap::new(),
        }
    }

    /// Call at the top of every `refresh_processes(dev)`. Seeing `dev` again means the
    /// previous pass is complete: prune to the pids the whole pass listed, then start anew.
    pub fn begin_device(&mut self, dev: &crate::model::DeviceId) {
        if self.pass_devs.contains(dev) {
            let live: Vec<u32> = self.pass_pids.drain().collect();
            self.cpu.prune(&live);
            self.ident.prune(&live);
            self.pass_devs.clear();
            self.pass_cpu.clear();
        }
        self.pass_devs.insert(dev.clone());
    }

    /// CPU% for `pid`, sampled at most once per pass (every device listing it this pass
    /// gets the same reading).
    pub fn cpu_pct(&mut self, pid: u32) -> Option<f32> {
        self.pass_pids.insert(pid);
        if let Some(v) = self.pass_cpu.get(&pid) {
            return *v;
        }
        let v = self.cpu.sample(pid);
        self.pass_cpu.insert(pid, v);
        v
    }

    /// `(user, start_ms)` for `pid` (see [`ProcIdentity::lookup`]).
    pub fn identity(&mut self, pid: u32) -> (Option<String>, Option<u64>) {
        self.pass_pids.insert(pid);
        self.ident.lookup(pid)
    }

    /// Pids the per-pid caches currently remember (tests).
    pub fn tracked_cpu_pids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.cpu.seen.keys().copied().collect();
        v.sort_unstable();
        v
    }
}

/// Sum of `utime` + `stime` (fields 14 and 15, 1-indexed) from a `/proc/<pid>/stat` line.
///
/// The classic parsing trap: field 2 is `comm`, the executable name in parentheses, and it can
/// contain spaces AND parentheses — e.g. a thread named `(my proc) worker` yields
/// `1234 ((my proc) worker) S ...`. Splitting the whole line on whitespace therefore mis-counts
/// fields. The robust fix the kernel itself documents: `comm` is wrapped in the FIRST `(` and
/// the LAST `)`, so slice from after the last `)` and field-count the tail. After that `)` the
/// fields are fixed-position and space-separated, with `state` first — so utime/stime are the
/// 12th and 13th tokens of the tail (stat fields 14/15 = tail positions 12/13, since the tail
/// begins at field 3 `state`).
pub fn parse_stat_ticks(stat: &str) -> Option<u64> {
    // Everything after the last ')' is the parentheses-free tail starting at the `state` field.
    let tail = stat.rsplit_once(')')?.1;
    let mut fields = tail.split_whitespace();

    // Tail field 1 is `state`; stat field 14 (utime) is tail field 12, field 15 (stime) is 13.
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    utime.checked_add(stime)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- cgroup parsing: realistic cgroup v2 content per runtime ----

    #[test]
    fn docker_scope_yields_short_id() {
        // systemd cgroup driver, cgroup v2: one `0::` line, docker scope under system.slice.
        let c = "0::/system.slice/docker-1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d.scope\n";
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
}

/// Break-it: fixed-seed randomized inputs over every `/proc` parser. Invariants: never
/// panic; a well-formed stat line parses to exactly what was encoded whatever `comm`
/// holds (spaces, parentheses, newlines, unicode); garbage is `None`, never a number.
#[cfg(test)]
mod fuzz {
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
            // 0.3.1: bare vendor tokens, login/openssl/curl forms.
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
        ] {
            let raw = keep.replace(' ', "\0");
            assert_eq!(
                parse_cmdline(raw.as_bytes()).as_deref(),
                Some(keep),
                "{keep}"
            );
        }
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
            parse_cmdline(b"python\0train.py\0--sigma\x000.5\0--epochs\x0090\0--lr\x003e-4")
                .as_deref(),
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
}
