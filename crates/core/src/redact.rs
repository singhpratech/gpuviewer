//! Secret redaction for process command lines and names, on every OS.
//!
//! Capture (the Linux backends, via `proc_meta`) redacts what it records, and `export`
//! re-applies [`redact_process_name`] to every process name it copies, so a recording
//! made before a redaction rule existed still leaves the machine clean. A heuristic by
//! nature: `export` additionally drops command lines unless `--keep-cmdline`.

/// Longest command line kept, in chars. The table truncates anyway; this bounds what a
/// `--json` consumer and the history db carry for a process with a 100 KB argv.
pub const CMDLINE_MAX_CHARS: usize = 240;

/// Longest command line (and redacted process name) kept, in UTF-8 BYTES — the second
/// half of the bound. A char cap alone let a line of 4-byte chars carry 960 bytes, so
/// the largest NDJSON frame depended on the script a command line is written in and the
/// tray's line cap (`gpuviewer_ipc::NDJSON_MAX_LINE_BYTES`) could not be sized from it.
/// Three bytes per char: every BMP script (CJK, and the U+FFFD that invalid UTF-8
/// decodes to) keeps its full [`CMDLINE_MAX_CHARS`]; only astral chars (emoji) cut
/// earlier.
pub const CMDLINE_MAX_BYTES: usize = 3 * CMDLINE_MAX_CHARS;

/// Longest user name / container label kept, in UTF-8 bytes (an ellipsis marks a cut).
/// Real ones are far shorter (useradd allows 32; `docker:<12 hex>`); the cap exists so a
/// hand-edited `/etc/passwd` or a `NAME_MAX` LXC directory name cannot grow every
/// process row of every frame without bound.
pub const LABEL_MAX_BYTES: usize = 64;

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
const SECRET_NAMES: &[&str] = &[
    "sig", "pw", "pat", "sas", "otp", "pin", "playpath", "streamid",
];

/// Whole option names (after the leading dashes) whose value is a stream key although no
/// segment says so: ffmpeg's RTMP `-rtmp_conn S:<key>` (the connect-object string some
/// ingest servers take the key in), and the same objects written librtmp-style inside
/// the URL argument (`rtmp://host/app/x conn=S:<key>`, and librtmp's Justin.tv
/// `jtv=<token>`). WHOLE names only, so `--max-conn 8` and `conn_timeout=5` stay
/// readable. `-rtmp_playpath` and `-streamid` are caught by their [`SECRET_NAMES`]
/// segments.
const SECRET_OPTIONS: &[&str] = &["rtmp_conn", "conn", "jtv"];

/// HTTP auth schemes: the word AFTER one of these is a credential (`Bearer eyJ…`,
/// `-H "Authorization: Basic dXNlcjpwYXNz"`, `Token abc`). The IANA-registered schemes
/// plus the vendor ones seen in the wild (`OAuth` — Twitch/streamlink, `Splunk` — HEC,
/// `SSWS` — Okta). A scheme NOT listed here still loses its credential after an
/// `Authorization` header name ([`auth_header_tail`]).
const AUTH_SCHEMES: &[&str] = &[
    "bearer",
    "basic",
    "token",
    "digest",
    "apikey",
    "oauth",
    "splunk",
    "ssws",
    "negotiate",
    "ntlm",
    "hoba",
    "mutual",
    "vapid",
    "dpop",
    "gnap",
    "privatetoken",
];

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
    // xAI, Grafana service-account tokens, DigitalOcean personal/OAuth/refresh tokens.
    ("xai-", 20),
    ("glsa_", 20),
    ("dop_v1_", 40),
    ("doo_v1_", 40),
    ("dor_v1_", 40),
    ("AKIA", 16),
];

/// A SendGrid API key at the start of `rest`: `SG.` + a ≥16-char run + `.` + a ≥16-char
/// run (the dots keep it out of the generic [`VENDOR_TOKENS`] shape). Returns its length.
fn sendgrid_at(rest: &str) -> Option<usize> {
    let tail = rest.strip_prefix("SG.")?;
    let a = tail.find(|c: char| !token_char(c)).unwrap_or(tail.len());
    let after = tail[a..].strip_prefix('.')?;
    let b = after.find(|c: char| !token_char(c)).unwrap_or(after.len());
    (a >= 16 && b >= 16).then_some(3 + a + 1 + b)
}

/// A Telegram bot token at the start of `rest`: a 6–12 digit bot id, `:`, and a ≥30-char
/// secret run. Returns `(id + colon len, secret len)` — the bot id stays readable.
fn telegram_at(rest: &str) -> Option<(usize, usize)> {
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if !(6..=12).contains(&digits) {
        return None;
    }
    let tail = rest[digits..].strip_prefix(':')?;
    let run = tail.find(|c: char| !token_char(c)).unwrap_or(tail.len());
    (run >= 30).then_some((digits + 1, run))
}

/// A Twitch stream key at the start of `rest`: `live_` + a 3–15 digit channel id + `_` +
/// a ≥20-char run. Returns `(prefix len, rest len)`: `live_` stays, the rest is the key.
fn twitch_at(rest: &str) -> Option<(usize, usize)> {
    let tail = rest.strip_prefix("live_")?;
    let digits = tail
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(tail.len());
    if !(3..=15).contains(&digits) {
        return None;
    }
    let after = tail[digits..].strip_prefix('_')?;
    let run = after
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(after.len());
    (run >= 20).then_some((5, digits + 1 + run))
}

/// A bare JWT at the start of `rest`: three or more `.`-separated base64url segments,
/// the first starting `eyJ` (a base64'd `{"`) — a JWS has three, a JWE (an encrypted
/// bearer token) five, and a dotted run is hidden WHOLE, so a later segment that happens
/// to start `eyJ` can never leave the head visible. Returns the length of the whole run.
/// Minimum segment lengths keep an `eyJ…` that is not a JWT (a dotted file name)
/// readable.
fn jwt_at(rest: &str) -> Option<usize> {
    if !rest.starts_with("eyJ") {
        return None;
    }
    let run = rest
        .find(|c: char| !(token_char(c) || c == '.'))
        .unwrap_or(rest.len());
    let segs: Vec<&str> = rest[..run].split('.').collect();
    (segs.len() >= 3 && segs[0].len() >= 10 && segs[1].len() >= 10).then_some(run)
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
            if let Some(len) = sendgrid_at(rest) {
                out.push_str("SG.***");
                rest = &rest[len..];
                changed = true;
                prev_is_token_char = true;
                continue;
            }
            if let Some((plen, run)) = vendor_token_at(rest)
                .or_else(|| telegram_at(rest))
                .or_else(|| twitch_at(rest))
            {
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

/// Live-streaming URL schemes. On RTMP the LAST path segment is the stream key
/// (`rtmp://a.rtmp.youtube.com/live2/<key>`, `rtmp://live.twitch.tv/app/<key>`): whoever
/// holds it can broadcast on that channel — and the canonical NVENC workload is exactly
/// `ffmpeg … -c:v h264_nvenc -f flv rtmp://…/<key>`. SRT/RIST carry it in the query
/// (`?streamid=…`, `?passphrase=…`, `?secret=…`).
const STREAM_SCHEMES: &[&str] = &[
    "rtmp", "rtmps", "rtmpe", "rtmpt", "rtmpte", "rtmpts", "srt", "rist",
];

/// Query parameters that carry a stream key on [`STREAM_SCHEMES`] URLs beyond the
/// generic secret-name rule (`passphrase`/`secret` are already caught by it).
const STREAM_KEY_PARAMS: &[&str] = &["streamid"];

pub(crate) fn looks_secret(name: &str) -> bool {
    let n = name
        .trim_start_matches('-')
        .trim_end_matches(':')
        .to_ascii_lowercase();
    SECRET_HINTS.iter().any(|h| n.contains(h))
        || SECRET_OPTIONS.contains(&n.as_str())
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
pub(crate) fn is_secret_identifier(word: &str) -> bool {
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

/// What follows an `Authorization`/`Proxy-Authorization` header name that ENDS `word`
/// with `:` or `=` — `Some("")` for the header word itself (`Authorization:`),
/// `Some("OAuth")` for a glued value (`Authorization:OAuth`,
/// `--twitch-api-header=Authorization=OAuth`), `None` when the word names no such header.
fn auth_header_tail(word: &str) -> Option<&str> {
    const NAME: &str = "authorization";
    if word.contains("://") {
        return None; // a URL's `?authorization=…` is the URL pass's business
    }
    let lower = word.to_ascii_lowercase();
    let at = lower.rfind(NAME)?;
    // Only an option FLAG that ends in the name (`--authorization=none`,
    // `--use-authorization=true`) is not a header: its value goes by the secret-name rule
    // and the next, unrelated argument (an input file) must stay readable. Anything else
    // in front of the name still makes it a header name — `X-Authorization:`,
    // `HTTP_AUTHORIZATION=`, `--header=Authorization=…`, `Accept:json;Authorization:…`,
    // `{Authorization:…`, a setproctitle `"Authorization:`, curl's glued
    // `-HAuthorization:` / `-sHAuthorization:`. The guard is deliberately that narrow: a
    // prefix it fails to recognize costs one over-redacted word, a missed header costs
    // the credential.
    let before = lower[..at].strip_suffix("proxy-").unwrap_or(&lower[..at]);
    if is_option_flag_prefix(before) {
        return None;
    }
    let rest = &word[at + NAME.len()..];
    let tail = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
    (!tail.contains([':', '='])).then_some(tail)
}

/// `before` (lowercased: the text ahead of an `authorization` name in one word) is an
/// option flag's own name — `--`, `--use-`, `-x_` — so the word is a flag such as
/// `--authorization=none`, not a header. A single-dash run of letters ending in `h` is
/// curl's clustered short options with `-H` last (`-h`, `-sh`, `-svh`): the header name
/// follows it glued, so that one IS a header.
fn is_option_flag_prefix(before: &str) -> bool {
    let Some(name) = before.strip_prefix('-') else {
        return false;
    };
    let short_cluster_ending_in_h = !name.starts_with('-')
        && name.ends_with('h')
        && name.chars().all(|c| c.is_ascii_alphabetic());
    !short_cluster_ending_in_h
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A word that could be an auth SCHEME (`GoogleLogin`, `AWS4-HMAC-SHA256`): a short
/// token of letters, digits and `-`, starting with a letter. A credential can look the
/// same, which is why an unlisted one is redacted together with the word after it.
fn scheme_shaped(word: &str) -> bool {
    (2..=32).contains(&word.len())
        && word.starts_with(|c: char| c.is_ascii_alphabetic())
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A word that can be an `Authorization` header's credential: not a flag, not a URL.
fn value_shaped(word: &str) -> bool {
    !word.is_empty() && !word.starts_with('-') && !word.contains("://")
}

/// Indices of the credential words an `Authorization` header leaves AFTER a scheme the
/// word-by-word pass cannot recognize as one: `Authorization: GoogleLogin <cred>`,
/// `Authorization:Custom <cred>`, `…header=Authorization=OAuth <cred>` (the inner
/// `name=value` pass redacts the glued scheme, never the next word). Without this the
/// SCHEME was redacted and the credential kept (`Authorization: *** LEAK`).
fn auth_credential_words(args: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    for i in 0..args.len() {
        let Some(tail) = auth_header_tail(&args[i]) else {
            continue;
        };
        // The scheme's index: glued into this word, or the next word.
        let (scheme, cred_at) = if tail.is_empty() {
            match args.get(i + 1) {
                Some(next) => (next.as_str(), i + 2),
                None => continue,
            }
        } else {
            (tail, i + 1)
        };
        // A listed scheme glued with `:` is handled in the main pass; everything else
        // that looks like a scheme owns the next value-shaped word as its credential.
        let glued_colon_listed = !tail.is_empty()
            && args[i][..args[i].len() - tail.len()].ends_with(':')
            && is_auth_scheme(tail);
        let spaced_listed = tail.is_empty() && is_auth_scheme(scheme);
        if glued_colon_listed || spaced_listed || !scheme_shaped(scheme) {
            continue;
        }
        if args.get(cred_at).is_some_and(|w| value_shaped(w)) {
            out.push(cred_at);
        }
    }
    out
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
    let stream = STREAM_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str());
    let path = if is_webhook && !path.is_empty() {
        "/***".to_string()
    } else {
        let (p, query) = match path.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (path, None),
        };
        let p = if stream && scheme.to_ascii_lowercase().starts_with("rtmp") {
            redact_stream_key(p)
        } else {
            p.to_string()
        };
        // RTMP keys can also sit INSIDE the query, past a `/`: YouTube's backup ingest
        // is `rtmp://b.rtmp.youtube.com/live2?backup=1` and OBS/ffmpeg append
        // `/<key>` to it, so the key lands in `backup`'s value.
        let (query, query_key) = match query {
            Some(q) if stream && scheme.to_ascii_lowercase().starts_with("rtmp") => {
                match q.rfind('/') {
                    Some(j) if j + 1 < q.len() => (Some(&q[..j]), "/***"),
                    _ => (Some(q), ""),
                }
            }
            q => (q, ""),
        };
        match query {
            Some(query) => {
                let q: Vec<String> = query
                    .split('&')
                    .map(|kv| match kv.split_once('=') {
                        Some((k, _))
                            if looks_secret(k)
                                || (stream
                                    && STREAM_KEY_PARAMS
                                        .contains(&k.to_ascii_lowercase().as_str())) =>
                        {
                            format!("{k}=***")
                        }
                        _ => kv.to_string(),
                    })
                    .collect();
                format!("{p}?{}{query_key}", q.join("&"))
            }
            None => p,
        }
    };
    Some(format!("{scheme}://{userinfo}{host}{path}"))
}

/// The length of a URL scheme followed by `://` at the start of `s` (`rtmp://` → 4), or
/// `None`: RFC 3986's `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`.
fn scheme_len(s: &str) -> Option<usize> {
    let end = s.find("://")?;
    let scheme = &s[..end];
    let mut chars = scheme.chars();
    (chars.next()?.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(end)
}

/// `s` with a leading `[...]` option block (ffmpeg's tee muxer: `[f=flv]rtmp://…`)
/// split off: `("[f=flv]", "rtmp://…")`; `("", s)` without one.
fn split_tee_options(s: &str) -> (&str, &str) {
    match s.strip_prefix('[').and_then(|r| r.find(']')) {
        Some(i) => s.split_at(i + 2),
        None => ("", s),
    }
}

/// How many URLs one word may hold behind its first before the rest of the word is
/// hidden whole ([`redact_nested_urls`]): each one is a pass over the word's tail, so a
/// hostile word of thousands of `://` must not cost thousands of passes.
pub(crate) const MAX_NESTED_URLS: usize = 32;

/// Where the URL scheme in front of a `://` at `sep` starts in `s` (`sep` itself when
/// no scheme character precedes it — `redact_url` still reads the URL).
fn scheme_start(s: &str, sep: usize) -> usize {
    s[..sep]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .last()
        .map_or(sep, |(i, _)| i)
}

/// `u` (a URL [`redact_url`] already redacted, which may carry more text) with every
/// further URL inside it redacted too: one nested in another's path or query
/// (`http://proxy/x?u=https://user@host/`), or listed after it (`https://a,https://b`).
/// Each pass reads the ALREADY-redacted text, so it only ever hides more: a secret query
/// value that swallowed a nested URL stays `***` whole. Past [`MAX_NESTED_URLS`] the
/// rest of the word is hidden.
fn redact_nested_urls(u: String) -> String {
    let mut done = String::new();
    let mut tail = u;
    for _ in 0..=MAX_NESTED_URLS {
        // `tail` starts with a URL: look past its own `://` for the next one.
        let Some(first) = tail.find("://") else {
            break;
        };
        let body = &tail[first + 3..];
        let Some(sep) = body.find("://") else {
            break;
        };
        let (prefix, url) = body.split_at(scheme_start(body, sep));
        let Some(next) = redact_url(url) else {
            break;
        };
        done.push_str(&tail[..first + 3]);
        done.push_str(prefix);
        tail = next;
    }
    // Still a URL behind the head after the cap: hide the rest rather than leave it unread.
    if let Some(first) = tail.find("://") {
        if tail[first + 3..].contains("://") {
            tail.truncate(first + 3);
            tail.push_str("***");
        }
    }
    done + &tail
}

/// [`redact_url`] for every URL INSIDE a word, not only a word that is one:
///
/// - the value of a `name=value` word (`location=rtmp://…/<key>`, GStreamer's
///   `rtmpsink`/`rtmp2sink`/`srtsink uri=…`, `--output=rtmp://…`): the URL starts at its
///   scheme, wherever that sits in the word;
/// - each output of ffmpeg's tee muxer, `rtmp://a/live/K1|[f=flv]rtmp://b/app/K2` (the
///   standard multistream form): split at a `|` only where a URL (optionally behind a
///   `[...]` option block) follows, so a `|` inside an ordinary query stays put.
///
/// `None` when the word holds no `scheme://`.
fn redact_urls(word: &str) -> Option<String> {
    if !word.contains("://") {
        return None;
    }
    // Split points: a `|` followed by `[opts]scheme://` or `scheme://`.
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    for (i, _) in word.match_indices('|') {
        let (_, rest) = split_tee_options(&word[i + 1..]);
        if scheme_len(rest).is_some() {
            parts.push(&word[start..i]);
            start = i + 1;
        }
    }
    parts.push(&word[start..]);
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    for part in parts {
        let (opts, rest) = split_tee_options(part);
        // The URL begins at the scheme in front of the first `://`; whatever precedes it
        // (`location=`, `--output=`) is kept as written.
        let Some(sep) = rest.find("://") else {
            out.push(part.to_string());
            continue;
        };
        let (prefix, url) = rest.split_at(scheme_start(rest, sep));
        match redact_url(url) {
            Some(u) => out.push(format!("{opts}{prefix}{}", redact_nested_urls(u))),
            None => out.push(part.to_string()),
        }
    }
    Some(out.join("|"))
}

/// An RTMP path with its stream key (the last non-empty segment after the application
/// name) replaced: `/live2/abcd-efgh` → `/live2/***`. A path of one segment is only the
/// application name (`rtmp://host/live`) and stays.
fn redact_stream_key(path: &str) -> String {
    let fragment = path.find('#').map_or("", |i| &path[i..]);
    let path = &path[..path.len() - fragment.len()];
    let segs: Vec<&str> = path.split('/').collect();
    let filled = segs.iter().filter(|s| !s.is_empty()).count();
    let Some(last) = segs.iter().rposition(|s| !s.is_empty()) else {
        return format!("{path}{fragment}");
    };
    if filled < 2 {
        return format!("{path}{fragment}");
    }
    let mut out: Vec<&str> = segs.clone();
    out[last] = "***";
    format!("{}{fragment}", out.join("/"))
}

/// Characters that end an UNQUOTED value inside a word (`a=1;AccountKey=…;b=2`,
/// `f(api_key=…,x=1)`, `?token=…&page=2`).
fn ends_inner_value(c: char) -> bool {
    matches!(c, ';' | ',' | '&' | ')' | '}' | ']' | '\'' | '"')
}

/// Redact every secret-named `key=value` INSIDE a word, not just one at its start: the
/// value of `api_key='…'` in `client=OpenAI(api_key='…')` (keyed on `client` by a split
/// at the first `=`), `AccountKey=…` in an Azure `;`-separated connection string,
/// `token=…` in a comma list. The key is the `[A-Za-z0-9_.-]` run before each `=`; a
/// quoted value runs to its closing quote, an unquoted one to [`ends_inner_value`].
/// `None` when nothing changed.
fn redact_inner_assignments(word: &str) -> Option<String> {
    let key_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    let mut out = String::new();
    let mut copied = 0;
    let mut scan = 0;
    while let Some(off) = word[scan..].find('=') {
        let eq = scan + off;
        // Key chars are ASCII, so the run's first byte is a char boundary even when a
        // multi-byte char sits right before it.
        let kstart = word[..eq]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| key_char(c))
            .last()
            .map_or(eq, |(i, _)| i);
        scan = eq + 1;
        if kstart == eq || !looks_secret(&word[kstart..eq]) {
            continue;
        }
        let mut vstart = eq + 1;
        let vend = match word[vstart..].chars().next() {
            Some(q @ ('\'' | '"')) => {
                vstart += 1;
                word[vstart..].find(q).map_or(word.len(), |p| vstart + p)
            }
            _ => word[vstart..]
                .find(ends_inner_value)
                .map_or(word.len(), |p| vstart + p),
        };
        // A value an earlier pass already redacted is left alone, including the rest of
        // the word it runs into (`streamid=***|[f=flv]rtmp://…`: the next tee output).
        if vend > vstart && !word[vstart..vend].starts_with("***") {
            out.push_str(&word[copied..vstart]);
            out.push_str("***");
            copied = vend;
        }
        scan = scan.max(vend);
    }
    (copied > 0).then(|| {
        out.push_str(&word[copied..]);
        out
    })
}

/// Redact `user:password@host` userinfo outside a URL: Go/MySQL DSNs
/// (`app:pw@tcp(db:3306)/x`), `--database=root:pw@localhost/x`. The password is the text
/// between the segment's first `:` and the `@`; the `@` must be followed by something
/// host-like. Image digests (`nginx:1.25@sha256:…`) are not userinfo. `None` when
/// nothing changed.
fn redact_userinfo(word: &str) -> Option<String> {
    let mut out = String::new();
    let mut copied = 0;
    for (at, _) in word.match_indices('@') {
        if at < copied {
            continue;
        }
        let after = &word[at + 1..];
        let host_like = after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '(' || c == '[');
        if !host_like
            || ["sha256:", "sha384:", "sha512:"]
                .iter()
                .any(|d| after.starts_with(d))
        {
            continue;
        }
        let seg_start = word[..at]
            .rfind(['=', '\'', '"', ',', ';', '(', '/', '@'])
            .map_or(0, |p| p + 1)
            .max(copied);
        let seg = &word[seg_start..at];
        if let Some(colon) = seg.find(':') {
            if colon + 1 < seg.len() && &seg[colon + 1..] != "***" {
                out.push_str(&word[copied..seg_start + colon + 1]);
                out.push_str("***");
                copied = at;
            }
        }
    }
    (copied > 0).then(|| {
        out.push_str(&word[copied..]);
        out
    })
}

/// Interpreters and launchers that run a script named by a LATER argument: the CLI that
/// decides how the arguments read (`wandb login KEY`) is then the first non-flag word
/// after them (`python3 ~/.local/bin/wandb login KEY`, `python -m wandb login KEY`,
/// `env WANDB_MODE=x wandb login KEY`).
fn is_interpreter(base: &str) -> bool {
    let b = base.trim_end_matches(".exe");
    let versioned = |prefix: &str| {
        b.strip_prefix(prefix)
            .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
    };
    versioned("python")
        || versioned("pypy")
        || matches!(
            b,
            "pythonw" | "node" | "ruby" | "perl" | "bash" | "sh" | "env"
        )
}

/// The index of the word naming the effective program: argv0, or — when argv0 is an
/// [`is_interpreter`] — the first later word that is neither a flag nor an `env`
/// assignment. Falls back to 0.
fn program_index(args: &[String]) -> usize {
    if !is_interpreter(&args[0].to_ascii_lowercase()) {
        return 0;
    }
    args.iter()
        .enumerate()
        .skip(1)
        .find(|(_, a)| !a.starts_with('-') && !a.contains('='))
        .map_or(0, |(i, _)| i)
}

/// Every whitespace/control-separated word of `s`, in order.
fn words_of(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .collect()
}

/// Words joined with single spaces, capped at [`CMDLINE_MAX_CHARS`] and
/// [`CMDLINE_MAX_BYTES`] with an ellipsis.
fn join_capped(args: &[String]) -> String {
    cap_text(&args.join(" "), CMDLINE_MAX_CHARS, CMDLINE_MAX_BYTES)
}

/// `s` cut to at most `max_chars` chars AND `max_bytes` UTF-8 bytes on a char boundary,
/// with `…` appended when anything was cut (a cut is never presented as the whole).
pub fn cap_text(s: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut end = 0;
    for (n, (i, c)) in s.char_indices().enumerate() {
        if n == max_chars || i + c.len_utf8() > max_bytes {
            return format!("{}…", &s[..end]);
        }
        end = i + c.len_utf8();
    }
    s.to_string()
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
/// - URL userinfo (`scheme://user:pass@host`), secret-looking query parameters, the
///   whole path of a webhook URL ([`WEBHOOK_HOSTS`]), the stream key of an RTMP URL and
///   `streamid` of an SRT/RIST one ([`STREAM_SCHEMES`]), and Twitch `live_…` keys;
/// - secret-named `key=value` pairs INSIDE a word ([`redact_inner_assignments`]), DSN
///   userinfo outside a URL ([`redact_userinfo`]), SendGrid and Telegram bot tokens;
/// - the CLI an interpreter runs decides the CLI rules (`python3 …/wandb login KEY`);
/// - a redacted value runs to the end of its argv element when it starts one
///   (`--passphrase 'correct horse battery staple'`, `API_TOKEN=Bearer X`), else to its
///   closing quote when it opens one; a glued scheme (`--token=Bearer X`) takes the next
///   word.
pub fn parse_cmdline(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    // Every argv element is split into whitespace-separated words. A process that
    // rewrites its title (setproctitle: gunicorn, celery, Ray workers, postgres) leaves
    // its WHOLE command line in argv[0] as one space-separated string — taken as one
    // opaque "program name", it skipped redaction entirely (`--api-key=…` leaked into the
    // recording and exports) and its "basename" was cut at the last '/' of some later
    // argument. Words are joined with single spaces below anyway, so splitting changes
    // nothing for an ordinary argv except collapsing tabs/newlines that would break a row.
    //
    // Each word keeps the index of the argv ELEMENT it came from (`elems`): a secret
    // value that is ONE element with spaces — a diceware passphrase after `--passphrase`,
    // `--password='a b'`, `--token=Bearer X`, `API_TOKEN=Bearer X` — is redacted whole,
    // never just its first word.
    let mut args: Vec<String> = Vec::new();
    let mut elems: Vec<usize> = Vec::new();
    for (e, element) in text.split('\0').enumerate() {
        for word in words_of(element) {
            args.push(word);
            elems.push(e);
        }
    }
    if args.is_empty() {
        return None;
    }
    args[0] = path_basename(&args[0]).to_string();
    redact_args(&mut args, &elems);
    Some(join_capped(&args))
}

/// Whether `base` (a lower-cased basename) is a POSIX-style shell whose `-c` takes a
/// command STRING that it word-splits itself.
fn is_shell(base: &str) -> bool {
    matches!(
        base.trim_end_matches(".exe"),
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "mksh" | "ash" | "busybox" | "fish"
    )
}

/// The argv elements that are a shell's `-c` command string: after a word naming a
/// [`is_shell`] that is its own element (`sh`, `/bin/bash`, also behind `env`/`nohup`),
/// its option elements (`-l`, `--login`, `-o pipefail`) are skipped up to a short-option
/// cluster holding `c` (`-c`, `-lc`, `-euc`); the element after that one is the script.
/// Empty for a process name (every word in element 0).
fn shell_script_elems(args: &[String], elems: &[usize]) -> Vec<usize> {
    let whole_elem = |i: usize| {
        (i == 0 || elems[i] != elems[i - 1]) && elems.get(i + 1).is_none_or(|e| *e != elems[i])
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let base = path_basename(&args[i]).to_ascii_lowercase();
        if !(whole_elem(i) && is_shell(&base)) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < args.len() && whole_elem(j) && args[j].starts_with(['-', '+']) {
            let w = &args[j];
            if w == "-o" || w == "+o" || w == "-O" || w == "+O" {
                j += 2;
                continue;
            }
            let cluster = &w[1..];
            if !w.starts_with("--")
                && !cluster.is_empty()
                && cluster.chars().all(|c| c.is_ascii_alphabetic())
                && cluster.contains('c')
            {
                if let Some(e) = elems.get(j + 1) {
                    out.push(*e);
                }
                break;
            }
            j += 1;
        }
        i = j.max(i + 1);
    }
    out
}

/// A value word that opens a quote it does not close (`'a`, `--password="a`): the quote
/// character, so the words up to the closing one are redacted with it. A value that ends
/// in a shell-escaped space (`a\` of `PASS=a\ b` in a `sh -c` script) continues too:
/// a backslash is returned, and the value runs on while each word ends in one.
fn open_quote(value: &str) -> Option<char> {
    let Some(q) = value.chars().next().filter(|c| *c == '\'' || *c == '"') else {
        return value.ends_with('\\').then_some('\\');
    };
    (value.len() == 1 || !value[1..].ends_with(q)).then_some(q)
}

/// The redaction rules of [`parse_cmdline`] applied in place to a non-empty word list.
/// `elems[i]` is the argv element word `i` came from (all 0 for a process name): a
/// secret value that STARTS an element owns the whole element (`--passphrase 'correct
/// horse battery staple'` → `--passphrase *** *** *** ***`), and one that opens a quote
/// inside an element owns the words up to the closing quote (`sh -c "mysql
/// --password='a b' db"`).
fn redact_args(args: &mut [String], elems: &[usize]) {
    debug_assert_eq!(args.len(), elems.len());
    // A shell's `-c` script is one argv element whose words the SHELL splits: there the
    // argument boundaries are gone, so a value that starts the element does not own the
    // rest of it (`sh -c "HF_TOKEN=x python app.py"` keeps `python app.py` readable) —
    // only the quote rule extends a value, as in a setproctitle line.
    let scripts = shell_script_elems(args, elems);
    let starts_elem =
        |i: usize| (i == 0 || elems[i] != elems[i - 1]) && !scripts.contains(&elems[i]);
    // The argv element whose remaining words are all part of a redacted value.
    let mut value_elem: Option<usize> = None;
    // An open quote inside element `.1`: words up to the one closing it are the value.
    let mut value_quote: Option<(char, usize)> = None;
    // The argv element a header word (`X-Api-Key:`) started: its value is the rest of it.
    let mut header_elem: Option<usize> = None;
    // The program whose flags decide what is a secret: argv0, or the script an
    // interpreter runs (`python3 …/bin/wandb login KEY`).
    let prog_at = program_index(args);
    let prog = args[prog_at]
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    let mut short_flags: Vec<(&str, bool)> = SHORT_PASSWORD_FLAGS
        .iter()
        .filter(|(p, _, _)| prog == *p)
        .map(|(_, f, attached)| (*f, *attached))
        .collect();
    let login_at = args
        .iter()
        .skip(prog_at + 1)
        .position(|a| a == "login")
        .map(|i| i + prog_at + 1);
    if LOGIN_CLIS.contains(&prog.as_str()) && login_at.is_some() {
        short_flags.push(("-p", true));
    }
    let positional_login = POSITIONAL_LOGIN_CLIS
        .contains(&prog.as_str())
        .then_some(login_at)
        .flatten();
    let auth_credentials = auth_credential_words(args);
    let mut redact_next = false;
    // The program word is checked too: a secret-shaped `KEY=value` is redacted wherever
    // it sits (a real program is never named `token=…`).
    for i in 0..args.len() {
        if value_elem.is_some_and(|e| e == elems[i]) {
            args[i] = "***".into();
            redact_next = false;
            continue;
        }
        value_elem = None;
        if let Some((q, e)) = value_quote {
            if e == elems[i] {
                // A backslash continuation ends at the first word without one.
                let closes = if q == '\\' {
                    !args[i].ends_with('\\')
                } else {
                    args[i].ends_with(q)
                };
                args[i] = "***".into();
                redact_next = false;
                if closes {
                    value_quote = None;
                }
                continue;
            }
            value_quote = None;
        }
        // The value redacted at word `i` (as `value`) extends to the rest of its argv
        // element when it starts one, else to its closing quote when it opens one.
        let extend =
            |value: &str, value_elem: &mut Option<usize>, quote: &mut Option<(char, usize)>| {
                if starts_elem(i) || header_elem == Some(elems[i]) {
                    *value_elem = Some(elems[i]);
                } else if let Some(q) = open_quote(value) {
                    *quote = Some((q, elems[i]));
                }
            };
        if auth_credentials.contains(&i) {
            extend(&args[i], &mut value_elem, &mut value_quote);
            args[i] = "***".into();
            redact_next = false;
            continue;
        }
        let a = args[i].clone();
        if redact_next {
            // `Authorization: Bearer xyz` — the header name armed the redaction, but the
            // next word is the scheme; keep the scheme readable and redact the credential.
            extend(&a, &mut value_elem, &mut value_quote);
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
        if i > prog_at {
            if let Some((flag, attached)) = short_flags.iter().find(|(f, _)| a.starts_with(f)) {
                if a == *flag {
                    redact_next = true;
                    continue;
                }
                if *attached {
                    extend(&a[flag.len()..], &mut value_elem, &mut value_quote);
                    args[i] = format!("{flag}***");
                    continue;
                }
                // Long-flag `--user=alice:pw` form.
                if flag.starts_with("--") && a[flag.len()..].starts_with('=') {
                    extend(&a[flag.len() + 1..], &mut value_elem, &mut value_quote);
                    args[i] = format!("{flag}=***");
                    continue;
                }
            }
        }
        if is_auth_scheme(&a) && i + 1 < args.len() {
            redact_next = true;
            continue;
        }
        if let Some(url) = redact_urls(&a) {
            args[i] = url;
            continue;
        }
        if let Some((k, v)) = a.split_once('=') {
            if looks_secret(k) {
                extend(v, &mut value_elem, &mut value_quote);
                args[i] = format!("{k}=***");
                // `--token=Bearer X`: a glued scheme's credential is the next word.
                let scheme = v.trim_start_matches(['\'', '"']);
                redact_next = i + 1 < args.len() && is_auth_scheme(scheme);
                continue;
            }
        } else if a.starts_with('-') && looks_secret(&a) {
            redact_next = true;
            continue;
        } else if i > 0 && a.ends_with(':') && looks_secret(&a) {
            // A header word: `Authorization: …`, `X-Api-Key: …`, `Cookie: …`.
            redact_next = true;
            if starts_elem(i) {
                header_elem = Some(elems[i]);
            }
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
                extend(v, &mut value_elem, &mut value_quote);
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
    // Last passes: secret assignments and userinfo INSIDE a word, then bare vendor
    // tokens wherever they survived (a positional `hf_…`, an `OPENAI=sk-…` whose name
    // gave no hint, a token inside a header value).
    for a in args.iter_mut() {
        for pass in [
            redact_inner_assignments,
            redact_userinfo,
            redact_vendor_tokens,
        ] {
            if let Some(r) = pass(a) {
                *a = r;
            }
        }
    }
}

/// One VALUE word (an environment variable's value, `proc_env`) through the same
/// shape-based passes as a command-line word: URL credentials/webhook paths, secret
/// `key=value` pairs and DSN userinfo inside it, then bare vendor tokens. Linux-only, like
/// its one caller (`/proc/<pid>/environ`).
///
/// Repeated to a fixed point: a pass can change how the NEXT one parses the word (a DSN
/// password hidden as `u:***@host` turns a `?` that ended a URL's authority into a
/// userinfo the URL rule then reads, and the query after it into one that can hold a
/// secret-named key). Every pass only hides, so the result is the most-hidden form; a
/// word still changing after [`MAX_VALUE_PASSES`] is hidden whole, never left half-read.
/// Found by the `proc_env` cargo-fuzz target (fuzz/regressions/proc_env/reparse-*).
#[cfg(target_os = "linux")]
pub(crate) fn redact_value_word(word: &str) -> String {
    let mut w = word.to_string();
    for _ in 0..MAX_VALUE_PASSES {
        let next = value_word_pass(&w);
        if next == w {
            return w;
        }
        w = next;
    }
    "***".to_string()
}

/// How many times [`redact_value_word`] re-reads a word before it hides it whole.
#[cfg(target_os = "linux")]
pub(crate) const MAX_VALUE_PASSES: usize = 4;

/// One pass of [`redact_value_word`].
#[cfg(target_os = "linux")]
fn value_word_pass(word: &str) -> String {
    let mut w = redact_urls(word).unwrap_or_else(|| word.to_string());
    for pass in [
        redact_inner_assignments,
        redact_userinfo,
        redact_vendor_tokens,
    ] {
        if let Some(r) = pass(&w) {
            w = r;
        }
    }
    w
}

/// Process names: argv0/image basenames, the home-directory rule, NVML's cut name.
mod names;
pub use names::*;

/// Fixed-seed corpus + fuzz suite: every documented leak shape is redacted, ordinary
/// command lines stay readable, and nothing panics on hostile bytes.
#[cfg(test)]
mod tests;
