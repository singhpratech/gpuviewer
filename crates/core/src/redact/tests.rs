use super::*;
use crate::fuzz::Rng;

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
                assert!(out.len() <= CMDLINE_MAX_BYTES + "…".len(), "{}", out.len());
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
        concat!("python train.py --wandb 0123456789abcdef0123", "456789abcdef01234567 --epochs KEEP61"),
        // Split so secret scanners do not mistake this fake key for a real one.
        concat!("app --maps AIza", "SyLEAK62abcdefghijklmnopqrstuvwxyz0 KEEP62"),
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
        // Cycle-2 grading: secrets INSIDE a word, more vendor shapes, DSN userinfo, and
        // the console-script shape of a positional-login CLI.
        "python -c client=OpenAI(api_key='LEAK80abc') KEEP80",
        "python -c client=OpenAI(api_key=\"LEAK81abc\",base_url=KEEP81)",
        "az storage blob upload --connection-string DefaultEndpointsProtocol=https;AccountName=KEEP82;AccountKey=LEAK82abc==;EndpointSuffix=core.windows.net",
        "grok xai-LEAK83abcdefghijklmnopqrstuvwxyz KEEP83",
        "grafana glsa_LEAK84abcdefghijklmnopqrstuvwxyz_0123abcd",
        "mail SG.LEAK85abcdefghijklmnop.qrstuvwxyzLEAK85abcdefghijklmnopqrstuvwx KEEP85",
        "doctl dop_v1_LEAK86abcdef0123456789abcdef0123456789abcdef0123456789abcd",
        "bot 123456789:AALEAK87abcdefghijklmnopqrstuvwxyz012 KEEP87",
        "migrate -dsn app:LEAK88@tcp(db:3306)/KEEP88",
        "svc --database=root:LEAK89@localhost/KEEP89",
        "python3 /home/u/.local/bin/wandb login LEAK90abc",
        "python -m wandb login LEAK91",
        "/usr/bin/python3.11 -u /opt/bin/huggingface-cli login LEAK92",
        "env WANDB_MODE=online wandb login LEAK93",
        "api https://x.example/cb?q=KEEP94 --conf=a=1,token=LEAK94,b=KEEP95",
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
        // Image digests, ssh/scp targets and ordinary comma-lists stay readable.
        "docker pull nginx:1.25@sha256:abcdef0123",
        "ssh git@github.com",
        "scp user@host:/srv/x .",
        "python train.py --mix=mixup=0.2,cutmix=1.0",
        "python -m torch.distributed.run --nproc 8 train.py",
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

/// Cycle-2 grading: a process whose argv[0] holds its whole command line (setproctitle,
/// `exec -a`) was recorded with name `train --api-key=SUPERSECRET123 hf_…` — into
/// history, NDJSON viewers and every export (which strips only the cmdline). The name
/// keeps its first word only, still redacted.
#[test]
fn process_names_never_carry_a_secret() {
    for (raw, want) in [
        (
            "train --api-key=LEAK1 hf_LEAK2abcdefghijklmnopqrstuvwxyz",
            "train --api-key=*** hf_***",
        ),
        ("Web Content", "Web Content"),
        ("GPU Process", "GPU Process"),
        ("wandb login LEAK7", "wandb login ***"),
        ("python3", "python3"),
        (
            "  gunicorn: worker [app] --token LEAK3",
            "gunicorn: worker [app] --token ***",
        ),
        ("--hf-token=LEAK4", "--hf-token=***"),
        ("hf_LEAK5abcdefghijklmnopqrstuvwxyz", "hf_***"),
        ("app:LEAK6@tcp(db)", "app:***@tcp(db)"),
        ("x\nGPU1 forged", "x GPU1 forged"),
        ("", ""),
        ("kworker/0:1", "kworker/0:1"),
        ("Xorg", "Xorg"),
    ] {
        let got = redact_process_name(raw);
        assert_eq!(got, want, "{raw:?}");
        assert!(!got.contains("LEAK"));
    }
    let mut rng = Rng::new(0x9A3E);
    for i in 0..5_000 {
        let secret = format!("S3CR3T{i:06}");
        let noise = rng.text(40);
        let raw = match i % 4 {
            0 => format!("{noise} --api-key={secret}"),
            1 => format!("x {noise} --password {secret}"),
            2 => format!("token={secret} {noise}"),
            _ => noise.clone(),
        };
        let got = redact_process_name(&raw);
        assert!(!got.contains(&secret), "{raw:?} -> {got:?}");
        assert!(
            !got.chars()
                .any(|c| c.is_control() || (c.is_whitespace() && c != ' ')),
            "{got:?}"
        );
    }
}

/// Every interior assignment shape keeps its secret out whatever surrounds it.
#[test]
fn interior_assignments_are_redacted_under_noise() {
    let mut rng = Rng::new(0x1A7E);
    let shapes = [
        "f(api_key='{S}')",
        "f(api_key=\"{S}\",x=1)",
        "A=1;AccountKey={S};B=2",
        "a=1,token={S},b=2",
        "u:{S}@tcp(db:3306)/x",
        "--db=root:{S}@localhost/x",
    ];
    for i in 0..5_000 {
        let secret = format!("S3CR3T{i:06}");
        let shape = rng.pick(&shapes).replace("{S}", &secret);
        let pre: String = rng.text(8).chars().filter(|c| !c.is_whitespace()).collect();
        let raw = format!("prog\0{pre}\0{shape}\0tail");
        let out = parse_cmdline(raw.as_bytes()).unwrap();
        assert!(!out.contains(&secret), "{raw:?} -> {out:?}");
    }
}

/// NVML's Linux process name is argv[0]: the basename is taken from its first word only.
#[test]
fn argv0_names_basename_the_first_word_only() {
    for (raw, want) in [
        ("/usr/bin/python3", "python3"),
        (
            "/usr/bin/python3 /x/y --api-key=LEAK1",
            "python3 /x/y --api-key=***",
        ),
        ("gunicorn: worker [app]", "gunicorn: worker [app]"),
        ("/", "/"),
        ("", ""),
    ] {
        assert_eq!(argv0_process_name(raw), want, "{raw:?}");
    }
}

/// Grading cycle 2: the README promises "the full list is in the guide", and cycle 1
/// added a dozen patterns the guide never named. Every rule table here must appear in
/// docs/guide.md, so a new pattern cannot ship undocumented.
#[test]
fn every_redaction_pattern_is_documented_in_the_guide() {
    let guide = include_str!("../../../../docs/guide.md");
    let lower = guide.to_ascii_lowercase();
    let named = |what: &str| guide.contains(&format!("`{what}`"));
    let mut missing: Vec<String> = Vec::new();
    for (prefix, _) in VENDOR_TOKENS {
        if !named(prefix) {
            missing.push(format!("vendor token {prefix}"));
        }
    }
    for cli in POSITIONAL_LOGIN_CLIS.iter().chain(LOGIN_CLIS) {
        if !named(cli) {
            missing.push(format!("login CLI {cli}"));
        }
    }
    for (prog, flag, _) in SHORT_PASSWORD_FLAGS {
        if !guide.contains(&format!("`{prog}")) || !guide.contains(flag) {
            missing.push(format!("{prog} {flag}"));
        }
    }
    for host in WEBHOOK_HOSTS {
        if !named(host) {
            missing.push(format!("webhook host {host}"));
        }
    }
    for scheme in AUTH_SCHEMES {
        if !lower.contains(&format!("`{scheme}`")) {
            missing.push(format!("auth scheme {scheme}"));
        }
    }
    for hint in SECRET_HINTS {
        if !guide.contains(hint) {
            missing.push(format!("secret hint {hint}"));
        }
    }
    for seg in SECRET_NAMES {
        if !named(seg) {
            missing.push(format!("secret segment {seg}"));
        }
    }
    for opt in SECRET_OPTIONS {
        if !named(opt) {
            missing.push(format!("secret option {opt}"));
        }
    }
    for (shape, what) in [
        ("location=rtmp://", "a stream URL as a name=value value"),
        ("|[f=flv]rtmp://", "the tee muxer's outputs"),
        ("?backup=1/***", "a stream key inside an RTMP query"),
        (
            "Proxy-Authorization:",
            "an unlisted scheme after an Authorization header",
        ),
        (
            "a quoted value with spaces",
            "a secret argv element with spaces is redacted whole",
        ),
        ("`--token=*** ***`", "a glued scheme takes the next word"),
        (
            "up to the closing quote",
            "the quote rule inside one element",
        ),
        ("`/home/<user>/`", "the Linux home-directory rule for names"),
        (
            "`/Users/<user>/`",
            "the macOS home-directory rule for names",
        ),
        (
            "`C:\\Users\\<user>\\`",
            "the Windows home-directory rule for names",
        ),
        ("127 bytes", "NVML's cut name"),
        (
            "event titles and evidence",
            "export's home rule for narrations",
        ),
    ] {
        if !guide.contains(shape) {
            missing.push(what.into());
        }
    }
    for scheme in STREAM_SCHEMES.iter().chain(STREAM_KEY_PARAMS) {
        if !named(scheme) {
            missing.push(format!("stream scheme/param {scheme}"));
        }
    }
    if !named("live_") {
        missing.push("Twitch live_ keys".into());
    }
    assert!(guide.contains("JWT"), "bare JWTs are a rule");
    assert!(guide.contains("40-hex"), "the wandb key rule");
    assert!(
        missing.is_empty(),
        "docs/guide.md omits redaction patterns: {missing:?}"
    );
}

/// Grading cycle 3: the canonical NVENC workload — `ffmpeg … -c:v h264_nvenc -f flv
/// rtmp://…/<key>` — kept its stream key verbatim, into history, the NDJSON/IPC stream
/// and `export --keep-cmdline`. Whoever holds the key can broadcast on that channel.
#[test]
fn streaming_keys_are_redacted() {
    for (raw, want) in [
        (
            "ffmpeg -i in.mp4 -c:v h264_nvenc -f flv rtmp://a.rtmp.youtube.com/live2/abcd-efgh-ijkl-mnop-qrst",
            "ffmpeg -i in.mp4 -c:v h264_nvenc -f flv rtmp://a.rtmp.youtube.com/live2/***",
        ),
        (
            "ffmpeg -f flv rtmp://live.twitch.tv/app/live_123456789_AbCdEfGhIjKlMnOpQrStUvWxYz01",
            "ffmpeg -f flv rtmp://live.twitch.tv/app/***",
        ),
        (
            "ffmpeg -f flv rtmps://live-api-s.facebook.com:443/rtmp/FB-1234-0-AbCdEf?s_bl=1",
            "ffmpeg -f flv rtmps://live-api-s.facebook.com:443/rtmp/***?s_bl=1",
        ),
        // A bare Twitch key anywhere (an OBS-style `--key` is caught by name anyway).
        (
            "streamer live_123456789_AbCdEfGhIjKlMnOpQrStUvWxYz01",
            "streamer live_***",
        ),
        (
            "ffmpeg -f mpegts srt://ingest.example:9000?streamid=LEAKKEY&latency=200",
            "ffmpeg -f mpegts srt://ingest.example:9000?streamid=***&latency=200",
        ),
        (
            "ffmpeg -f mpegts srt://ingest.example:9000?passphrase=LEAKPASS&mode=caller",
            "ffmpeg -f mpegts srt://ingest.example:9000?passphrase=***&mode=caller",
        ),
        (
            "ffmpeg -f mpegts rist://ingest.example:5000?secret=LEAKSECRET",
            "ffmpeg -f mpegts rist://ingest.example:5000?secret=***",
        ),
        // Readability: an RTMP application name alone is not a key; neither is a word
        // that merely starts `live_`, nor a non-streaming URL's last segment.
        ("ffplay rtmp://localhost/live", "ffplay rtmp://localhost/live"),
        ("ffplay rtmp://localhost/live/", "ffplay rtmp://localhost/live/"),
        ("python live_2024_report.py", "python live_2024_report.py"),
        (
            "wget https://example.com/models/llama.bin",
            "wget https://example.com/models/llama.bin",
        ),
        // Grading cycle 1 (0.3 A-checklist 14.1): a stream URL that is the VALUE of a
        // `name=value` word was never parsed as a URL — GStreamer's sinks, `--output=`.
        (
            "gst-launch-1.0 videotestsrc ! x264enc ! flvmux ! rtmpsink location=rtmp://a.rtmp.youtube.com/live2/LEAKKEY1",
            "gst-launch-1.0 videotestsrc ! x264enc ! flvmux ! rtmpsink location=rtmp://a.rtmp.youtube.com/live2/***",
        ),
        (
            "gst-launch-1.0 flvmux ! rtmp2sink location=rtmps://ingest.example/app/LEAKKEY2",
            "gst-launch-1.0 flvmux ! rtmp2sink location=rtmps://ingest.example/app/***",
        ),
        (
            "gst-launch-1.0 mpegtsmux ! srtsink uri=srt://h:9000?streamid=LEAKKEY3&latency=200",
            "gst-launch-1.0 mpegtsmux ! srtsink uri=srt://h:9000?streamid=***&latency=200",
        ),
        (
            "obs-cli --output=rtmp://h/live/LEAKKEY4",
            "obs-cli --output=rtmp://h/live/***",
        ),
        // ffmpeg's tee muxer, the standard multistream form: EVERY output's key goes.
        (
            "ffmpeg -f tee rtmp://h/live/LEAKKEY5|rtmp://h2/app/LEAKKEY6",
            "ffmpeg -f tee rtmp://h/live/***|rtmp://h2/app/***",
        ),
        (
            "ffmpeg -f tee [f=flv]rtmp://host/live/LEAKKEY7|[f=flv:onfail=ignore]rtmp://h2/app/LEAKKEY8",
            "ffmpeg -f tee [f=flv]rtmp://host/live/***|[f=flv:onfail=ignore]rtmp://h2/app/***",
        ),
        (
            "ffmpeg -f tee [f=mpegts]srt://h:9000?streamid=LEAKKEY9|[f=flv]rtmps://h2/app/LEAKKEYA",
            "ffmpeg -f tee [f=mpegts]srt://h:9000?streamid=***|[f=flv]rtmps://h2/app/***",
        ),
        // ffmpeg's RTMP options that carry the key outside the URL.
        (
            "ffmpeg -f flv -rtmp_playpath LEAKKEYB rtmp://h/live",
            "ffmpeg -f flv -rtmp_playpath *** rtmp://h/live",
        ),
        (
            "ffmpeg -f flv -rtmp_conn S:LEAKKEYC rtmp://h/live",
            "ffmpeg -f flv -rtmp_conn *** rtmp://h/live",
        ),
        (
            "ffmpeg -f mpegts -streamid LEAKKEYD srt://h:9000",
            "ffmpeg -f mpegts -streamid *** srt://h:9000",
        ),
        // Checklist cycle 3: the same connect object written librtmp-style inside the
        // URL argument (`"rtmp://h/app/x conn=S:<key>"`) kept the key; so did librtmp's
        // Justin.tv `jtv=<token>`.
        (
            "ffmpeg -f flv rtmp://h/app/x conn=S:LEAKCN01",
            "ffmpeg -f flv rtmp://h/app/*** conn=***",
        ),
        (
            "rtmpdump -r rtmp://h/app conn=B:1 conn=S:LEAKCN02 -o out.flv",
            "rtmpdump -r rtmp://h/app conn=*** conn=*** -o out.flv",
        ),
        (
            "rtmpdump -r rtmp://h/app jtv=LEAKJTV1 -o out.flv",
            "rtmpdump -r rtmp://h/app jtv=*** -o out.flv",
        ),
        // Readability: only the WHOLE names `conn`/`jtv` are stream options — a
        // connection-count flag or a `conn_timeout=` setting stays as written.
        (
            "tool --max-conn 8 in.bin conn_timeout=5",
            "tool --max-conn 8 in.bin conn_timeout=5",
        ),
        // A `|` that is not a tee separator stays inside its URL, query rules intact.
        (
            "curl https://h/x?a=1|b&token=LEAKTOKEN",
            "curl https://h/x?a=1|b&token=***",
        ),
        // Checklist cycle 2: YouTube's official BACKUP ingest is `…/live2?backup=1`, and
        // OBS/ffmpeg append the key after it — inside the query, past a `/`.
        (
            "ffmpeg -f flv rtmp://b.rtmp.youtube.com/live2?backup=1/LEAKBK01",
            "ffmpeg -f flv rtmp://b.rtmp.youtube.com/live2?backup=1/***",
        ),
        (
            "ffmpeg -f flv rtmps://b.rtmps.youtube.com/live2?backup=1/LEAKBK02",
            "ffmpeg -f flv rtmps://b.rtmps.youtube.com/live2?backup=1/***",
        ),
        (
            "gst-launch-1.0 flvmux ! rtmpsink location=RTMP://b.rtmp.youtube.com/live2?backup=1/LEAKBK03",
            "gst-launch-1.0 flvmux ! rtmpsink location=RTMP://b.rtmp.youtube.com/live2?backup=1/***",
        ),
        // The backup server alone (no key yet) stays readable.
        (
            "ffplay rtmp://b.rtmp.youtube.com/live2?backup=1",
            "ffplay rtmp://b.rtmp.youtube.com/live2?backup=1",
        ),
        // Readability: a `name=value` URL with no key in it is left as written.
        (
            "gst-launch-1.0 rtmpsrc location=rtmp://localhost/live ! fakesink",
            "gst-launch-1.0 rtmpsrc location=rtmp://localhost/live ! fakesink",
        ),
    ] {
        let got = parse_cmdline(raw.replace(' ', "\0").as_bytes()).unwrap();
        assert_eq!(got, want, "{raw:?}");
        assert!(!got.contains("LEAK") && !got.contains("AbCdEf"), "{got:?}");
        // A process name goes through the same rules.
        let name = redact_process_name(raw);
        assert!(
            !name.contains("LEAK") && !name.contains("AbCdEf"),
            "{name:?}"
        );
    }
}

/// Checklist cycle 2: an `Authorization` header whose scheme is not a listed one had its
/// SCHEME redacted and the credential after it kept verbatim (`Authorization: *** LEAK`).
/// Every registered/vendor scheme keeps its name and loses the credential; an unknown
/// scheme-shaped word after the header name takes the word after it down too.
#[test]
fn authorization_headers_lose_the_credential_whatever_the_scheme() {
    for (raw, want) in [
        (
            "curl -H Authorization: OAuth LEAKA1 https://api.example.com/KEEPA1",
            "curl -H Authorization: OAuth *** https://api.example.com/KEEPA1",
        ),
        (
            "curl -H Authorization: Splunk LEAKA2 https://hec.example:8088/services/collector",
            "curl -H Authorization: Splunk *** https://hec.example:8088/services/collector",
        ),
        (
            "curl -H Authorization: SSWS LEAKA3 https://acme.okta.com/api/v1/users",
            "curl -H Authorization: SSWS *** https://acme.okta.com/api/v1/users",
        ),
        (
            "curl -H Authorization:Negotiate LEAKA4 https://h",
            "curl -H Authorization:Negotiate *** https://h",
        ),
        // A scheme nobody listed: both words go (a credential and a scheme look alike).
        (
            "curl -H Authorization: GoogleLogin LEAKA5 -X POST https://h",
            "curl -H Authorization: *** *** -X POST https://h",
        ),
        (
            "curl -H Proxy-Authorization: Custom LEAKA6 https://h",
            "curl -H Proxy-Authorization: *** *** https://h",
        ),
        (
            "curl -H Authorization:Custom LEAKA7 https://h",
            "curl -H Authorization:*** *** https://h",
        ),
        // streamlink's glued `=` form.
        (
            "streamlink --twitch-api-header=Authorization=OAuth LEAKA8 twitch.tv/x best",
            "streamlink --twitch-api-header=Authorization=*** *** twitch.tv/x best",
        ),
        (
            "tool --header=Authorization=Bearer LEAKA9",
            "tool --header=Authorization=*** ***",
        ),
        // A bare credential (no scheme) followed by a URL or a flag: only it goes.
        (
            "curl -H Authorization: LEAKAA https://h/KEEPAA",
            "curl -H Authorization: *** https://h/KEEPAA",
        ),
        (
            "curl -H Authorization: LEAKAB -d KEEPAB",
            "curl -H Authorization: *** -d KEEPAB",
        ),
        // curl's glued `-H` form is a header name too.
        (
            "curl -HAuthorization: Custom LEAKAC https://h/KEEPAC",
            "curl -HAuthorization: *** *** https://h/KEEPAC",
        ),
        // Checklist cycle 3 (regression from the unknown-scheme rule): a FLAG that ends in
        // `authorization=` is not a header name. Its value goes by the secret-name rule;
        // the next, unrelated argument (the input file) must stay readable.
        (
            "prog --authorization=none input.txt",
            "prog --authorization=*** input.txt",
        ),
        (
            "prog --use-authorization=true model.bin",
            "prog --use-authorization=*** model.bin",
        ),
        (
            "prog --authorization: none input.txt",
            "prog --authorization: *** input.txt",
        ),
        (
            "prog --use_authorization=true model.bin",
            "prog --use_authorization=*** model.bin",
        ),
        // Checklist cycle 4 (regression from the cycle-3 flag guard, which accepted only an
        // empty, `-h`, `=` or quote prefix): every OTHER prefixed header name lost only its
        // scheme and leaked the credential. Only a flag prefix is refused now.
        (
            "curl -H X-Authorization: Custom LEAKB1 https://h/KEEPB1",
            "curl -H X-Authorization: *** *** https://h/KEEPB1",
        ),
        (
            "curl -sHAuthorization: Custom LEAKB2 https://h/KEEPB2",
            "curl -sHAuthorization: *** *** https://h/KEEPB2",
        ),
        (
            "env HTTP_AUTHORIZATION=Custom LEAKB3 KEEPB3",
            "env HTTP_AUTHORIZATION=*** *** KEEPB3",
        ),
        (
            "prog --headers=Accept:json;Authorization:Custom LEAKB4 KEEPB4",
            "prog --headers=Accept:json;Authorization:Custom *** KEEPB4",
        ),
        (
            "prog --headers=Accept:json,Authorization:Custom LEAKB5 KEEPB5",
            "prog --headers=Accept:json,Authorization:Custom *** KEEPB5",
        ),
        (
            "prog {Authorization:Custom LEAKB6} KEEPB6",
            "prog {Authorization:*** *** KEEPB6",
        ),
        (
            "prog [Authorization:Custom LEAKB7] KEEPB7",
            "prog [Authorization:*** *** KEEPB7",
        ),
        (
            "prog (Authorization:Custom LEAKB8) KEEPB8",
            "prog (Authorization:*** *** KEEPB8",
        ),
        (
            "prog x-authorization=Custom LEAKB9 KEEPB9",
            "prog x-authorization=*** *** KEEPB9",
        ),
        (
            "prog --set=hdr.Authorization:Custom LEAKBA KEEPBA",
            "prog --set=hdr.Authorization:Custom *** KEEPBA",
        ),
        (
            "prog header.Authorization=Custom LEAKBB KEEPBB",
            "prog header.Authorization=*** *** KEEPBB",
        ),
        (
            "curl -H Proxy-Authorization:SharedKey LEAKBC https://h/KEEPBC",
            "curl -H Proxy-Authorization:*** *** https://h/KEEPBC",
        ),
    ] {
        let got = parse_cmdline(raw.replace(' ', "\0").as_bytes()).unwrap();
        assert_eq!(got, want, "{raw:?}");
        assert!(!got.contains("LEAK"), "{got:?}");
        let name = redact_process_name(raw);
        assert!(!name.contains("LEAK"), "{name:?}");
    }
}

/// Checklist cycle 3 (4.2): command lines were capped in CHARS only, so a CJK line, a
/// Latin-1 path (each invalid byte decodes to a 3-byte U+FFFD) or an emoji line carried
/// 3–4× the bytes of an ASCII one — and the tray's NDJSON line cap was sized from ASCII.
/// Every command line and process name is now bounded in bytes too, cut on a char
/// boundary, with the ellipsis marking the cut.
#[test]
fn command_lines_are_capped_in_bytes_as_well_as_chars() {
    let max = CMDLINE_MAX_BYTES + "…".len();
    let cjk = "訓練".repeat(300);
    let emoji = "\u{1F680}".repeat(300);
    for (label, raw) in [
        ("cjk", cjk.as_bytes().to_vec()),
        ("latin-1", vec![0xE9u8; 400]),
        ("emoji", emoji.as_bytes().to_vec()),
    ] {
        let out = parse_cmdline(&raw).unwrap();
        assert!(out.len() <= max, "{label}: {} bytes", out.len());
        assert!(out.ends_with('…'), "{label}: the cut is marked");
        let name = redact_process_name(&String::from_utf8_lossy(&raw));
        assert!(name.len() <= max, "{label} name: {} bytes", name.len());
    }
    // A BMP script keeps its full char budget: 3 bytes per char fits exactly.
    let out = parse_cmdline(cjk.as_bytes()).unwrap();
    assert_eq!(out.chars().count(), CMDLINE_MAX_CHARS + 1);
    let out = parse_cmdline(&[0xE9u8; 400]).unwrap();
    assert_eq!(out.chars().count(), CMDLINE_MAX_CHARS + 1);
    // Astral chars hit the byte cap first: 180 four-byte chars, then the ellipsis.
    let out = parse_cmdline(emoji.as_bytes()).unwrap();
    assert_eq!(out.chars().count(), CMDLINE_MAX_BYTES / 4 + 1);
    // ASCII is unchanged: 240 chars, and a short line is never touched.
    let out = parse_cmdline("x".repeat(500).as_bytes()).unwrap();
    assert_eq!(out, format!("{}…", "x".repeat(CMDLINE_MAX_CHARS)));
    assert_eq!(
        parse_cmdline(b"python\0train.py").unwrap(),
        "python train.py"
    );
    // The helper itself: a cut never splits a char and is always marked.
    assert_eq!(cap_text("ab", 2, 2), "ab");
    assert_eq!(cap_text("abc", 2, 9), "ab…");
    assert_eq!(cap_text("aé", 9, 2), "a…");
    assert_eq!(cap_text("", 0, 0), "");
}

/// Grading cycle 5 (row 14): a secret value that is ONE argv element with spaces leaked
/// everything after its first word — `parse_cmdline` flattened argv into words before
/// redacting, so `--passphrase 'correct horse battery staple'` kept three words of the
/// passphrase. The cases here are REAL argv splits (`|` = the NUL between elements).
#[test]
fn a_secret_argv_element_with_spaces_is_redacted_whole() {
    for (argv, want) in [
        (
            "gpg|--passphrase|correct horse battery LEAK1|-d|KEEP1",
            "gpg --passphrase *** *** *** *** -d KEEP1",
        ),
        (
            "mysql|--password=two LEAK2|KEEP2",
            "mysql --password=*** *** KEEP2",
        ),
        ("app|--auth=Bearer LEAK3|KEEP3", "app --auth=*** *** KEEP3"),
        (
            "app|--auth|Bearer LEAK4|KEEP4",
            "app --auth Bearer *** KEEP4",
        ),
        ("tool|--token=Bearer LEAK5", "tool --token=*** ***"),
        (
            "tool|--authorization=Bearer LEAK6",
            "tool --authorization=*** ***",
        ),
        (
            "app|API_TOKEN=Bearer LEAK7|KEEP7",
            "app API_TOKEN=*** *** KEEP7",
        ),
        (
            "python|train.py|--hf-token|hf_x LEAK8|--epochs|KEEP8",
            "python train.py --hf-token *** *** --epochs KEEP8",
        ),
        ("env|API_KEY=a b LEAK9|app", "env API_KEY=*** *** *** app"),
        // A glued scheme owns the next word even as separate elements.
        (
            "tool|--token=Bearer|LEAK10|KEEP10",
            "tool --token=*** *** KEEP10",
        ),
        // Header values: the rest of the header's element.
        (
            "curl|-H|X-Api-Key: a LEAK11|https://example.com/KEEP11",
            "curl -H X-Api-Key: *** *** https://example.com/KEEP11",
        ),
        (
            "curl|-H|Authorization: Bearer x LEAK12|KEEP12",
            "curl -H Authorization: Bearer *** *** KEEP12",
        ),
        (
            "curl|-H|Authorization:Bearer x LEAK13|KEEP13",
            "curl -H Authorization:Bearer *** *** KEEP13",
        ),
        ("mysql|-pa LEAK14|KEEP14", "mysql -p*** *** KEEP14"),
        (
            "curl|--user=alice:a LEAK15|KEEP15",
            "curl --user=*** *** KEEP15",
        ),
        // Inside ONE element (a `sh -c` script, a setproctitle line) the boundary is
        // gone: a value that opens a quote runs to the closing quote, a glued scheme
        // takes the next word, and everything else stays readable.
        (
            "sh|-c|mysql --password='a LEAK16 b' KEEP16",
            "sh -c mysql --password=*** *** *** KEEP16",
        ),
        (
            "sh|-c|app --password \"x LEAK17\" --epochs KEEP17",
            "sh -c app --password *** *** --epochs KEEP17",
        ),
        (
            "sh|-c|tool --token=Bearer LEAK18 --epochs KEEP18",
            "sh -c tool --token=*** *** --epochs KEEP18",
        ),
        (
            "sh|-c|app KEY=\"Bearer LEAK19\" KEEP19",
            "sh -c app KEY=*** *** KEEP19",
        ),
        // A value that is one element without spaces still ends at its element.
        (
            "tool|--password|hunter2|--epochs|KEEP20",
            "tool --password *** --epochs KEEP20",
        ),
    ] {
        let raw = argv.replace('|', "\0");
        let out = parse_cmdline(raw.as_bytes()).unwrap();
        assert_eq!(out, want, "{argv:?}");
        assert!(!out.contains("LEAK"), "{argv:?} -> {out:?}");
    }
    // The same shapes as process names (no element boundaries): quotes mark the value.
    for (name, want) in [
        (
            "train --password 'a b LEAK1' --epochs 3",
            "train --password *** *** *** --epochs 3",
        ),
        (
            "train API_TOKEN=\"Bearer LEAK2\" x",
            "train API_TOKEN=*** *** x",
        ),
        ("train --token=Bearer LEAK3 x", "train --token=*** *** x"),
    ] {
        assert_eq!(redact_process_name(name), want, "{name:?}");
    }
    // Fuzz: a multi-word secret element after every secret-name shape, with noise
    // elements around it — no word of the secret survives, and the element after it does.
    let mut rng = Rng::new(0xE1E7);
    let shapes = [
        "--password\0{S}",
        "--password={S}",
        "--token=Bearer {S}",
        "API_TOKEN={S}",
        "--auth\0Bearer {S}",
        "-H\0X-Api-Key: {S}",
    ];
    for i in 0..3_000 {
        let words: Vec<String> = (0..1 + i % 4).map(|w| format!("S{i}x{w}LEAK")).collect();
        let shape = rng.pick(&shapes).replace("{S}", &words.join(" "));
        let raw = format!("prog\0--a\0{shape}\0KEEPTAIL");
        let out = parse_cmdline(raw.as_bytes()).unwrap();
        assert!(!out.contains("LEAK"), "{raw:?} -> {out:?}");
        assert!(out.ends_with(" KEEPTAIL"), "{raw:?} -> {out:?}");
    }
}

/// Grading cycle 5 (row 14): NVML's Linux process name is argv[0] cut at 127 bytes. A
/// cut just after a '/' left an empty basename, and the fallback kept the WHOLE path —
/// `/home/<user>/Documents/…/cdbc841b1ffbaedc/` was recorded, reported and exported as
/// the process name.
#[test]
fn a_process_name_never_keeps_a_home_directory() {
    let user = "Quxzy7user";
    // The exact shape of the leak: 127 bytes ending in '/'.
    let mut cut = format!("/home/{user}/Documents/gpuviewer/.claude/worktrees/wf_e6a62dfb-d0e-12/target/debug/build/gpuviewer-gui/");
    while cut.len() < NVML_NAME_CUT_BYTES - 17 {
        cut.push('a');
    }
    cut.push_str("/cdbc841b1ffbaed/");
    assert_eq!(cut.len(), NVML_NAME_CUT_BYTES);
    assert_eq!(argv0_process_name(&cut), "cdbc841b1ffbaed");
    // At the cut, the untruncated argv[0] from /proc wins.
    let full = format!("{cut}build-script-build\0--flag\0/home/{user}/x");
    assert_eq!(
        nvml_process_name(&cut, Some(full.as_bytes())),
        "build-script-build"
    );
    // No /proc (gone, hidepid): the cut name, still basenamed.
    assert_eq!(nvml_process_name(&cut, None), "cdbc841b1ffbaed");
    // Under the cut, /proc is not consulted.
    assert_eq!(
        nvml_process_name("/usr/bin/python3", Some(b"other\0")),
        "python3"
    );
    for (raw, want) in [
        (format!("/home/{user}/"), "***".to_string()),
        (format!("/home/{user}"), "***".to_string()),
        (
            format!("/home/{user}/bin/train --data /home/{user}/d"),
            "train --data /home/***/d".to_string(),
        ),
        (
            format!("python /Users/{user}/x.py"),
            "python /Users/***/x.py".to_string(),
        ),
        (
            format!("app --cfg=/var/home/{user}/c.yml"),
            "app --cfg=/var/home/***/c.yml".to_string(),
        ),
        (
            format!(r"C:\Users\{user}\app.exe --x"),
            r"C:\Users\***\app.exe --x".to_string(),
        ),
        (
            format!("tool c:/users/{user}/f"),
            "tool c:/users/***/f".to_string(),
        ),
        ("/".into(), "/".into()),
        ("kworker/0:1".into(), "kworker/0:1".into()),
        ("/usr/lib/xorg/Xorg".into(), "Xorg".into()),
    ] {
        assert_eq!(redact_process_name(&raw), want, "{raw:?}");
        assert!(!argv0_process_name(&raw).contains(user), "{raw:?}");
    }
    // Idempotent: export re-applies it to names capture already cleaned.
    let once = redact_process_name(&format!("/home/{user}/bin/a /home/{user}/b"));
    assert_eq!(redact_process_name(&once), once);
    // Image paths (NVML on Windows, the OS process query): a trailing separator never
    // keeps the path.
    assert_eq!(image_name(&format!(r"C:\Users\{user}\proj\")), "proj");
    assert_eq!(image_name(r"C:\Program Files\App\app.exe"), "app.exe");
    // Every cut of a home path, at every byte, as argv[0] or as an image path: no
    // prefix of the user name longer than 2 chars survives (`/home/Qu` is still the
    // user segment, so it goes too).
    let path = format!("/home/{user}/projects/train/run.sh --out /home/{user}/o");
    for end in 1..=path.len() {
        let name = argv0_process_name(&path[..end]);
        assert!(!name.contains("Qux"), "{:?} -> {name:?}", &path[..end]);
        let name = redact_process_name(&path[..end]);
        assert!(!name.contains("Qux"), "{:?} -> {name:?}", &path[..end]);
    }
    let win = format!(r"C:\Users\{user}\projects\app.exe");
    for end in 1..=win.len() {
        let name = image_name(&win[..end]);
        assert!(!name.contains("Qux"), "{:?} -> {name:?}", &win[..end]);
    }
}

/// Found by the `proc_env` cargo-fuzz target (a second redaction pass found a secret the
/// first left visible): only the FIRST `scheme://` of a word was a URL, so credentials in
/// a URL nested in another's path or query (a proxy/redirect parameter, a login
/// `return_to`) were shown — `https://LEAK@host` userinfo with no `:` is no DSN, so no
/// later rule caught it. Every further URL in a word goes through the same rules, on the
/// already-redacted text, so a secret query value that swallowed a nested URL stays
/// hidden whole.
#[test]
fn every_url_in_a_word_is_redacted_not_only_the_first() {
    for (raw, want) in [
        (
            "git\0clone\0http://proxy/x?u=https://LEAK1@github.com/r",
            "git clone http://proxy/x?u=https://***@github.com/r",
        ),
        (
            "app\0--next=https://a/login?return_to=https://LEAK2:LEAK3@b/c?token=LEAK4",
            "app --next=https://a/login?return_to=https://***@b/c?token=***",
        ),
        (
            "app\0https://a/?token=https://LEAK5@b/",
            "app https://a/?token=***",
        ),
        (
            "app\0https://a/x,ftp://u:LEAK6@b/,https://KEEP@c.example",
            "app https://a/x,ftp://***@b/,https://***@c.example",
        ),
    ] {
        assert_eq!(
            parse_cmdline(raw.as_bytes()).as_deref(),
            Some(want),
            "{raw:?}"
        );
    }
    // A word of many URLs: past MAX_NESTED_URLS the rest is hidden, never left unread.
    let many: String = (0..MAX_NESTED_URLS + 5)
        .map(|i| format!("https://LEAK{i}@h{i}/"))
        .collect::<Vec<_>>()
        .join(",");
    let out = redact_urls(&many).unwrap();
    assert!(!out.contains("LEAK"), "{out}");
    assert!(out.ends_with("://***"), "{out}");
    assert_eq!(out.matches("://").count(), MAX_NESTED_URLS + 2, "{out}");
}

/// The fuzz input itself (fuzz/regressions/proc_env/url-behind-a-hidden-assignment): an inner `key=`
/// assignment hid the first URL, which left a second one behind it unredacted.
#[cfg(target_os = "linux")]
#[test]
fn a_url_behind_a_hidden_assignment_is_redacted() {
    let w = redact_value_word("x=0_12CkeyhA=*uu\u{fffd}://u\u{fffd}ppos\u{fffd}'res://LEAK@pw");
    assert!(!w.contains("LEAK"), "{w}");
    assert_eq!(redact_value_word(&w), w, "a second pass finds nothing more");
}

/// Found by the `proc_env` cargo-fuzz target after the 0.3 lane merge
/// (fuzz/regressions/proc_env/reparse-*; the inputs minus the target's first, plant-
/// selector byte): a pass changed how the next one parsed the word — a DSN password
/// hidden as `u:***@host` became URL userinfo on a re-read, and the query behind it then
/// held a secret-named key — so a second pass over the shown text hid more than the first.
/// `redact_value_word` now runs to a fixed point: what is shown is already the most-hidden
/// form, and a word that never settles is hidden whole.
#[cfg(target_os = "linux")]
#[test]
fn an_environment_value_is_redacted_to_a_fixed_point() {
    use crate::proc_env::redact_environ;
    for raw in [
        &b"H\x19\x98\x19\x19\x19\x19_=\xff//u:p?://\x8b\xbc?w@T?A=\xff//u:p?://\x8b\xbc?w@T?F\xf2=//u:p?://u:?w@TF\xf2=//u:p?cert://%:?w@T?F\xf2=6"[..],
        &b"S_=\xff//u:p?://u:?w@HSE\xb6\xff`BS_=\xff/F=0p?:/_URb\xea\xff\xce\xce112CkeyCkyhA=\x04\x00\x00\x00\x00\x00\x00\x00\xbappo\xff\xff\xff\xff1?F2Ck"[..],
    ] {
        let out = redact_environ(raw);
        let again = redact_environ(out.join("\0").as_bytes());
        assert_eq!(again, out, "a second pass changed what the first showed");
    }
    // The shape itself: a DSN password then a secret-named query key behind it.
    let w = redact_value_word("cert://%:?w@T?Fx=6//u:p?://u:?w@H?a=b&api_key=");
    assert_eq!(redact_value_word(&w), w);
    assert!(!w.contains(":?w@"), "{w}");
}

/// Found by the `proc_env` cargo-fuzz target (fuzz/regressions/proc_env/jwe-chain): a bare
/// token was a JWT only with EXACTLY three segments, so a five-segment JWE
/// (`eyJ<header>.<key>.<iv>.<ciphertext>.<tag>`, an encrypted bearer token) was shown
/// whole — or, when a later segment happened to start `eyJ`, only its tail was hidden
/// and a second pass found the head. A dotted `eyJ…` run of three or more segments goes.
#[test]
fn a_jwe_and_longer_dotted_tokens_are_redacted_whole() {
    let jwe = concat!(
        "eyJhbGciOiJSU0EtT0FFUCIsImVuYyI6IkEyNTZHQ00ifQ",
        ".OKOawDo13gRp2ojaHV7LFpZcgV7T6DVZKTyKOMTYUmKoTCVJRgckCL9kiMT03JGeipsEdY3mx_etLbbWSrFr05kLzcSr4qKAq7YN7e9jwQRb23nfa6c9d-StnImGyFDbSv04uVuxIp5Zms1gNxKKK2Da14B8S4rzVRltdYwam_lDp5XnZAYpQdb76FdIKLaVmqgfwX7XWRxv2322i-vDxRfqNzo_tETKzpVLzfiwQyeyPGLBIO56YJ7eObdv0je81860ppamavo35UgoRdbYaBcoh9QcfylQr66oc6vFWXRcZ_ZT2LawVCWTIy3brGPi6UklfCpIMfIjf7iGdXKHzg",
        ".48V1_ALb6US04U3b",
        ".5eym8TW_c8SuK0ltJ3rpYIzOeDQz7TALvtu6UG9oMo4vpzs9tX_EFShS8iB7j6jiSdiwkIr3ajwQzaBtQD_A",
        ".XFBoMYUZodetZdvTiFvSkQ",
    );
    let out = parse_cmdline(format!("app\0decrypt\0{jwe}\0KEEP").as_bytes()).unwrap();
    assert_eq!(out, "app decrypt eyJ*** KEEP");
    // The fuzz shape: a later segment starting `eyJ` once hid only the tail.
    let chain = "eyJSRLas-kI.CRo_ecNas-kI.eyJSRLas-kI.CRo_ecNas-kI.CENO_";
    assert_eq!(redact_vendor_tokens(chain).as_deref(), Some("eyJ***"));
    // A dotted name too short to be a token stays readable, as before.
    assert_eq!(redact_vendor_tokens("eyJ.a.b"), None);
}

/// Fix round (fix1): eb4e3f1 let a value that STARTS an argv element own the whole
/// element — right for `--password|a b c`, wrong for a shell's `-c` script, whose words
/// the shell splits. `sh -c "HF_TOKEN=… python app.py --port 7860"` (a common container
/// entrypoint) became `sh -c HF_TOKEN=*** *** *** *** ***`, hiding which program runs.
/// In a script only the quote rule (and a backslash-escaped space) extends a value, as
/// docs/guide.md says; outside one, an element that IS the value is still redacted whole.
#[test]
fn a_shell_script_element_keeps_its_program_readable() {
    let hf = concat!("hf_", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789");
    for (argv, want) in [
        (
            format!("/bin/sh|-c|HF_TOKEN={hf} python app.py --port 7860"),
            "sh -c HF_TOKEN=*** python app.py --port 7860".to_string(),
        ),
        (
            "sh|-c|WANDB_API_KEY=LEAK1 exec python train.py --epochs 3".into(),
            "sh -c WANDB_API_KEY=*** exec python train.py --epochs 3".into(),
        ),
        (
            "bash|-lc|--password=LEAK2 python run.py".into(),
            "bash -lc --password=*** python run.py".into(),
        ),
        // Options before -c, behind a launcher, and `-o name` taking its own value.
        (
            "env|FOO=1|/usr/bin/bash|--login|-o|pipefail|-euc|API_KEY=LEAK3 ./serve".into(),
            "env FOO=1 /usr/bin/bash --login -o pipefail -euc API_KEY=*** ./serve".into(),
        ),
        // The quote rule still runs to the closing quote inside a script…
        (
            "sh|-c|PASS='a LEAK4 b' python app.py".into(),
            "sh -c PASS=*** *** *** python app.py".into(),
        ),
        // …and a shell-escaped space keeps the value going.
        (
            "sh|-c|PASS=a\\ LEAK5\\ b python app.py".into(),
            "sh -c PASS=*** *** *** python app.py".into(),
        ),
        // A glued scheme still takes the next word.
        (
            "sh|-c|TOKEN=Bearer LEAK6 python app.py".into(),
            "sh -c TOKEN=*** *** python app.py".into(),
        ),
        // Not a script: an element that IS the value is still redacted whole.
        (
            "env|API_KEY=a b LEAK7|app".into(),
            "env API_KEY=*** *** *** app".into(),
        ),
        (
            "sh|--password|a b LEAK8|x".into(),
            "sh --password *** *** *** x".into(),
        ),
        // The element after the script is the shell's $0, not a script.
        (
            "sh|-c|true|API_KEY=a LEAK9".into(),
            "sh -c true API_KEY=*** ***".into(),
        ),
    ] {
        let raw = argv.replace('|', "\0");
        let out = parse_cmdline(raw.as_bytes()).unwrap();
        assert_eq!(out, want, "{argv:?}");
        assert!(
            !out.contains("LEAK") && !out.contains(hf),
            "{argv:?} -> {out:?}"
        );
    }
    // A process name has no element boundaries: unaffected by the script rule.
    assert_eq!(
        redact_process_name("sh -c API_KEY=x python app.py"),
        "sh -c API_KEY=*** python app.py"
    );
}
