//! A shell's `-c` command string (`sh -c "HF_TOKEN=… python app.py"`) is ONE argv
//! element whose words the shell splits: inside it a value that starts the element does
//! not own the rest of it, so [`super::redact_args`] needs to know which elements those
//! are.

use super::*;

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
pub(super) fn shell_script_elems(args: &[String], elems: &[usize]) -> Vec<usize> {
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
