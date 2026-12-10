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

/// Record why `p`'s `/proc`-sourced columns are "—" (`ProcessSample::absence`): a
/// process whose `/proc/<pid>` is not visible here (another user's under `hidepid`, or
/// gone) is [`crate::absence::cause::PROC_UNREADABLE`] for every such column; a visible
/// one with no CPU% yet is on its first reading (a rate needs two).
pub fn note_proc_absences(p: &mut crate::model::ProcessSample) {
    note_proc_absences_at(std::path::Path::new("/proc"), p);
}

/// [`note_proc_absences`] against a `/proc`-shaped root (tests).
pub fn note_proc_absences_at(root: &std::path::Path, p: &mut crate::model::ProcessSample) {
    use crate::absence::cause;
    let host_cols = [
        ("cpu_pct", p.cpu_pct.is_none()),
        ("user", p.user.is_none()),
        ("start_ms", p.start_ms.is_none()),
        ("cmdline", p.cmdline.is_none()),
        ("host_mem_bytes", p.host_mem_bytes.is_none()),
    ];
    if host_cols.iter().all(|(_, missing)| !missing) {
        return;
    }
    let visible = root.join(p.pid.to_string()).join("stat").exists();
    for (field, missing) in host_cols {
        if !missing {
            continue;
        }
        if !visible {
            p.note_absent(field, cause::PROC_UNREADABLE);
        } else if field == "cpu_pct" {
            p.note_absent(field, cause::FIRST_SAMPLE);
        }
    }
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
const LOGIN_CLIS: &[&str] = &[
    "docker", "podman", "nerdctl", "buildah", "skopeo", "helm", "az",
];

/// CLIs whose `login` subcommand takes the credential as a POSITIONAL word (`wandb login
/// <40-hex key>`, `wandb login --relogin <key>`): every non-flag word after `login` is
/// redacted. (Their `--token`/`--key` flags are already caught by [`SECRET_HINTS`].)
const POSITIONAL_LOGIN_CLIS: &[&str] = &["wandb", "huggingface-cli", "hf", "replicate"];

/// Vendor token prefixes recognised ANYWHERE in a word, with the minimum length of the
/// `[A-Za-z0-9_-]` run that must follow before it counts as a token: a bare
/// `hf_…`/`ghp_…`/`sk-…` pasted as a positional argument has no secret-looking flag in
/// front of it. The prefix stays (it says what kind of credential was there); the rest
/// becomes `***`. The minimums keep ordinary words readable: `sk-learn`, `hf_hub`,
/// `AKIA` in prose. Longest prefixes first (`sk-ant-` before `sk-`). `AKIA` (an AWS
/// access key id) must be followed by exactly 16 upper-case letters/digits.
const VENDOR_TOKENS: &[(&str, usize)] = &[
    ("github_pat_", 20),
    // Stripe live/test secret and restricted keys.
    ("sk_live_", 16),
    ("sk_test_", 16),
    ("rk_live_", 16),
    ("rk_test_", 16),
    // Groq, npm, PyPI upload tokens, Replicate.
    ("gsk_", 20),
    ("npm_", 30),
    ("pypi-", 20),
    ("r8_", 20),
    // Google API keys: `AIza` + 35 chars.
    ("AIza", 35),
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
    ("xoxe-", 10),
    ("xoxs-", 10),
    ("AKIA", 16),
];

/// A bare JWT at the start of `rest`: three `.`-separated base64url segments, the first
/// starting `eyJ` (a base64'd `{"`). Returns the length of the whole token. Minimum
/// segment lengths keep an `eyJ…` that is not a JWT (a dotted file name) readable.
fn jwt_at(rest: &str) -> Option<usize> {
    if !rest.starts_with("eyJ") {
        return None;
    }
    let run = rest
        .find(|c: char| !(token_char(c) || c == '.'))
        .unwrap_or(rest.len());
    let segs: Vec<&str> = rest[..run].split('.').collect();
    (segs.len() == 3 && segs[0].len() >= 10 && segs[1].len() >= 10).then_some(run)
}

/// A 40-hex-digit word: the shape of a Weights & Biases API key. Redacted only when the
/// word before it names wandb (`wandb login <key>`, `--wandb <key>`, `--wandb-key <key>`)
/// — a bare 40-hex word is far more often a git commit id.
fn is_hex40(word: &str) -> bool {
    word.len() == 40 && word.bytes().all(|b| b.is_ascii_hexdigit())
}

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
            if let Some(len) = jwt_at(rest) {
                out.push_str("eyJ***");
                rest = &rest[len..];
                changed = true;
                prev_is_token_char = true;
                continue;
            }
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

/// Whole name segments that make a POSITIONAL word a secret's name (the `NAME VALUE`
/// form). Stricter than [`SECRET_HINTS`]' substring match, because a positional word is
/// far more often data: `keypoint_rcnn` must not swallow the word after it.
const SECRET_WORDS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "passphrase",
    "pass",
    "pwd",
    "key",
    "apikey",
    "auth",
    "credential",
    "credentials",
    "cookie",
    "jwt",
    "sig",
    "pw",
    "pat",
    "otp",
];

/// A bare identifier word (letters, digits, `_`, `-`; no `.` or `/`, so `key_points.py`
/// and `models/keyframes` stay paths) with a [`SECRET_WORDS`] segment: `aws_secret_access_key`,
/// `password`, `GITHUB_TOKEN`.
fn is_secret_identifier(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && word.to_ascii_lowercase().split(['-', '_']).any(|seg| {
            SECRET_WORDS.contains(&seg.trim_end_matches('s')) || SECRET_WORDS.contains(&seg)
        })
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
///   `github_pat_…`, `sk-…`/`sk-ant-…`, `sk_live_…`/`rk_live_…`, `xox[abpes]-…`, `AKIA…`,
///   `AIza…`, `glpat-…`, `gsk_…`, `npm_…`, `pypi-…`, `r8_…`), prefix kept, and bare JWTs
///   (`eyJ….….…` → `eyJ***`);
/// - the positional value after a secret NAME word (`aws configure set
///   aws_secret_access_key X`, [`SECRET_WORDS`]), every positional word after `login` for
///   [`POSITIONAL_LOGIN_CLIS`] (`wandb login KEY`), `az login -p PASS`, and a 40-hex
///   W&B key after a word naming wandb (`--wandb KEY`);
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
    let login_at = args
        .iter()
        .skip(1)
        .position(|a| a == "login")
        .map(|i| i + 1);
    if LOGIN_CLIS.contains(&prog.as_str()) && login_at.is_some() {
        short_flags.push(("-p", true));
    }
    let positional_login = POSITIONAL_LOGIN_CLIS
        .contains(&prog.as_str())
        .then_some(login_at)
        .flatten();
    let mut redact_next = false;
    // The program word is checked too: a secret-shaped `KEY=value` is redacted wherever
    // it sits (a real program is never named `token=…`).
    for i in 0..args.len() {
        let a = args[i].clone();
        if redact_next {
            // `Authorization: Bearer xyz` — the header name armed the redaction, but the
            // next word is the scheme; keep the scheme readable and redact the credential.
            if !is_auth_scheme(&a) {
                args[i] = "***".into();
                // `Bearer password X`: a redacted word that was itself a secret's NAME
                // still owns the word after it.
                redact_next = i + 1 < args.len() && is_secret_identifier(&a);
            }
            continue;
        }
        // `wandb login <key>`: positional words after `login` are the credential.
        if positional_login.is_some_and(|l| i > l) && !a.starts_with('-') {
            args[i] = "***".into();
            continue;
        }
        // A W&B key after a word naming wandb (`--wandb <key>`).
        if i > 0 && is_hex40(&a) && args[i - 1].to_ascii_lowercase().contains("wandb") {
            args[i] = "***".into();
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
        } else if i > 0
            && i + 1 < args.len()
            && is_secret_identifier(&a)
            && !args[i + 1].starts_with('-')
        {
            // A positional secret NAME followed by its value: `aws configure set
            // aws_secret_access_key X`, `vault write … password X`, `gh secret set TOKEN X`.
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

/// The version of an in-tree kernel GPU driver (amdgpu, i915, xe): there is no driver
/// version distinct from the kernel, so it is the running kernel's release — read from
/// `<root>/proc/sys/kernel/osrelease` and labeled as such ("amdgpu (in-tree, kernel
/// 6.8.0-40-generic)"), never passed off as a vendor driver version. Absent, empty or
/// unprintable → `None`.
pub fn in_tree_driver_version(root: &std::path::Path, driver: &str) -> Option<String> {
    let raw = std::fs::read_to_string(root.join("proc/sys/kernel/osrelease")).ok()?;
    parse_in_tree_driver_version(&raw, driver)
}

/// The pure half of [`in_tree_driver_version`].
pub fn parse_in_tree_driver_version(osrelease: &str, driver: &str) -> Option<String> {
    let rel = osrelease.trim();
    let ok = !rel.is_empty() && rel.len() <= 64 && rel.chars().all(|c| c.is_ascii_graphic());
    ok.then(|| format!("{driver} (in-tree, kernel {rel})"))
}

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

/// `state` (stat field 3, `R`/`S`/`Z`…) — tail position 0 after the LAST `)` (same
/// comm-with-parens trap as [`parse_stat_ticks`]).
pub fn parse_stat_state(stat: &str) -> Option<char> {
    let tail = stat.rsplit_once(')')?.1;
    tail.split_whitespace().next()?.chars().next()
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
mod tests;

/// Break-it: fixed-seed randomized inputs over every `/proc` parser. Invariants: never
/// panic; a well-formed stat line parses to exactly what was encoded whatever `comm`
/// holds (spaces, parentheses, newlines, unicode); garbage is `None`, never a number.
#[cfg(test)]
mod fuzz;
