//! Claims the user-facing docs make about platforms and the Homebrew tap, pinned
//! against what ships and what the tap does today. A submodule of `packaging.rs` (which
//! is at its size allowance) and, like it, excluded from the tui tarball: it reads the
//! repository through `../../`. No test here spawns a process.

use super::read;

/// Files a user reads to decide what to install or to learn the product: the README, the
/// install guide and the text shipped inside the archives, the site, the long-form guides,
/// the launch drafts and the release notes' source.
const USER_FACING_DOCS: &[&str] = &[
    "README.md",
    "CHANGELOG.md",
    "crates/gui/README.md",
    "crates/tray/README.md",
    "docs/guide.md",
    "docs/honesty.md",
    "docs/performance.md",
    "docs/index.html",
    "docs/manual/README.md",
    "docs/packaging/installing.md",
    "docs/packaging/INSTALL-macos.txt",
    "docs/packaging/README-windows.txt",
    "docs/launch/README.md",
    "docs/launch/show-hn.md",
    "docs/launch/reddit-rust.md",
    "docs/launch/reddit-linux.md",
    "docs/launch/reddit-localllama.md",
    "docs/launch/reddit-nvidia.md",
    "docs/launch/this-week-in-rust.md",
    "docs/launch/urlo-update.md",
    "packaging/README.md",
];

/// Every bare `v1` / `v1.5` / `v2` word in `text` that is not the NDJSON stream's own
/// version (`ndjson-v1`, `NDJSON v1`, "additive fields only within v1"). Version-like
/// words with more digits (`v1.0`, `v3.0`, `v0.2.2`) are not roadmap labels.
fn roadmap_labels(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut hits = Vec::new();
    for (i, _) in text.match_indices('v') {
        if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
            continue;
        }
        let rest = &text[i + 1..];
        let label = if rest.starts_with("1.5") {
            "v1.5"
        } else if rest.starts_with('1') {
            "v1"
        } else if rest.starts_with('2') {
            "v2"
        } else {
            continue;
        };
        let after = &text[i + label.len()..];
        let mut it = after.chars();
        let next = it.next();
        let next_digit = it.next().is_some_and(|c| c.is_ascii_digit());
        if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            || (next == Some('.') && next_digit)
        {
            continue; // v1.0, v20, v2x: a different token
        }
        let before = &text[..i];
        if label == "v1"
            && ["ndjson-", "NDJSON ", "within "]
                .iter()
                .any(|p| before.ends_with(p))
        {
            continue;
        }
        let line = text[..i].matches('\n').count() + 1;
        hits.push(format!("line {line}: {label}"));
    }
    hits
}

/// Checklist row 11 (cycle 5): installing.md said "Linux from v1, Windows from v1.5, macOS
/// Apple Silicon from v2" and titled its sections "Windows (x86_64), from v1.5" / "macOS
/// (Apple Silicon), from v2". Those are internal roadmap milestones, not product versions:
/// the product is 0.3.0 and its Windows and macOS assets ship today, so a reader took them
/// to mean "not supported in the version I am installing". User-facing docs state the
/// platforms plainly, and every in-page link in the install guide still lands on a heading.
#[test]
fn user_docs_name_platforms_not_roadmap_milestones() {
    assert_eq!(
        roadmap_labels("Linux from v1, Windows from v1.5, macOS from v2."),
        ["line 1: v1", "line 1: v1.5", "line 1: v2"]
    );
    assert!(
        roadmap_labels("ndjson-v1.md, NDJSON v1, within v1, gpu_metrics v1.0, v0.3.0").is_empty()
    );
    for f in USER_FACING_DOCS {
        let hits = roadmap_labels(&read(f));
        assert!(
            hits.is_empty(),
            "{f} presents roadmap labels as versions (the product is {}): {hits:?}",
            env!("CARGO_PKG_VERSION")
        );
    }

    let install = read("docs/packaging/installing.md");
    let flat = install.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains(
            "Prebuilt binaries cover Linux x86_64 and ARM64, Windows x86_64 and ARM64, and macOS on Apple Silicon"
        ),
        "the install guide states the shipped platforms plainly"
    );
    assert!(flat.contains("[platform table](../../README.md#platform-support)"));
    assert!(read("README.md").contains("\n## Platform support\n"));
    // GitHub's heading slug: lowercase, keep alphanumerics, '-' and '_', spaces become '-'.
    let slug = |h: &str| -> String {
        h.trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
            .map(|c| if c == ' ' { '-' } else { c })
            .collect()
    };
    let mut in_code = false;
    let mut anchors = Vec::new();
    for line in install.lines() {
        if line.starts_with("```") {
            in_code = !in_code;
        } else if !in_code && line.starts_with('#') {
            anchors.push(slug(line.trim_start_matches('#')));
        }
    }
    for heading in ["windows-x86_64-and-arm64", "macos-apple-silicon"] {
        assert!(anchors.iter().any(|a| a == heading), "{anchors:?}");
    }
    let mut links = 0;
    for (i, _) in install.match_indices("](#") {
        let target = &install[i + 3..];
        let target = &target[..target.find(')').expect("closed link")];
        assert!(
            anchors.iter().any(|a| a == target),
            "installing.md links to #{target}, which no heading produces ({anchors:?})"
        );
        links += 1;
    }
    assert!(links >= 8, "only {links} in-page links checked");
}

/// Checklist rows 10.4/11.1 (cycle 5): the tap's formula moves only when its `bump.yml` is
/// run by hand (or its daily schedule fires) — the release-dispatch listener is staged, not
/// live. packaging/README.md said the tap "bumps itself", the README said the workflow was
/// "run on release day" without saying by whom, and the release notes told people to `brew
/// install` the moment a release was published, before any bump. Every doc that describes
/// the bump now says it is manual and that a release does not trigger it by itself.
#[test]
fn every_doc_describes_the_homebrew_bump_as_it_works_today() {
    let flat = |f: &str| read(f).split_whitespace().collect::<Vec<_>>().join(" ");
    for (f, manual, not_automatic) in [
        (
            "README.md",
            "run by hand on release day with a daily schedule as a backstop",
            "publishing a release does not trigger it yet",
        ),
        (
            "docs/packaging/installing.md",
            "it is run by hand on release day",
            "Publishing a release does not bump the formula by itself yet",
        ),
        (
            "packaging/README.md",
            "when it is run by hand on release day",
            "Until then a release does not bump the formula by itself",
        ),
        (
            "docs/launch/README.md",
            "is run by hand on release day",
            "the release does not bump it by itself yet",
        ),
        (
            ".github/workflows/release.yml",
            "its `bump.yml` is run by hand after publishing",
            "once the tap's formula has been bumped to this release",
        ),
    ] {
        let t = flat(f);
        assert!(t.contains(manual), "{f} must say the bump is run by hand");
        assert!(
            t.contains(not_automatic),
            "{f} must say a release does not bump it"
        );
    }
    for f in USER_FACING_DOCS
        .iter()
        .chain([&".github/workflows/release.yml"])
    {
        let t = flat(f).to_lowercase();
        for stale in [
            "bumps itself",
            "bumped automatically",
            "automatically bumped",
            "auto-bump",
            "within a day",
            "within minutes",
        ] {
            assert!(!t.contains(stale), "{f} still says {stale:?}");
        }
    }
}

/// Speed superlatives in `text` (case-insensitive), each as "line N: word". Quoting the
/// rule itself — `no "fastest"` in the honesty contract — is not a claim.
fn speed_superlatives(text: &str) -> Vec<String> {
    const BANNED: &[&str] = &["fastest", "blazing", "lightning-fast", "lightning fast"];
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let lower = line.to_lowercase();
        for word in BANNED {
            let mut from = 0;
            while let Some(at) = lower[from..].find(word) {
                let abs = from + at;
                if !lower[..abs].ends_with("no \"") {
                    hits.push(format!("line {}: {word}", i + 1));
                }
                from = abs + word.len();
            }
        }
    }
    hits
}

/// Ship review (cycle 4): docs/honesty.md says the marketing follows the same rules —
/// no benchmark claims, no "fastest" — yet the Pages site said "the fastest way to find
/// out what you get on your machine is to run it" (the README already said "quickest").
/// No user-facing doc, the site and the launch drafts included, uses a speed superlative.
#[test]
fn no_user_facing_doc_claims_to_be_the_fastest() {
    assert_eq!(
        speed_superlatives("so the Fastest way\nno \"fastest\", no numbers\nblazing"),
        ["line 1: fastest", "line 3: blazing"]
    );
    for f in USER_FACING_DOCS {
        let hits = speed_superlatives(&read(f));
        assert!(
            hits.is_empty(),
            "{f} makes a speed claim the honesty contract bans (docs/honesty.md): {hits:?}"
        );
    }
}

/// Ship review (cycle 4): install.sh's header promised "~/.local/bin or /usr/local/bin
/// if it is user-writable on macOS" while the code always installs to
/// `$HOME/.local/bin` — and a curl|sh script's header is exactly what a careful user
/// reads before running it. The documented default must be the code's default, and
/// every directory the header entry names must be one the code can pick.
#[test]
fn install_sh_documents_the_bin_dir_it_really_uses() {
    let s = read("install.sh");
    let code: String = s
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        code.contains("bin_dir=\"${GPUVIEWER_BIN_DIR:-$HOME/.local/bin}\""),
        "install.sh's bin-dir default moved; update this test and the header together"
    );
    let start = s
        .find("#   GPUVIEWER_BIN_DIR")
        .expect("install.sh documents GPUVIEWER_BIN_DIR");
    let rest = &s[start + 1..];
    let entry = &s[start..start + 1 + rest.find("#   GPUVIEWER_").unwrap_or(rest.len())];
    assert!(
        entry.contains("default: ~/.local/bin"),
        "the header states the default: {entry}"
    );
    for word in entry.split(|c: char| c.is_whitespace() || c == ',' || c == ')' || c == '(') {
        if let Some(dir) = word
            .strip_prefix('~')
            .or(word.starts_with('/').then_some(word))
        {
            assert!(
                code.contains(dir),
                "install.sh's header names {word}, which the code never installs to: {entry}"
            );
        }
    }
    let guide = read("docs/packaging/installing.md");
    assert!(guide.contains("**install.sh** installs to `~/.local/bin`"));
}
