# Security Policy

## Supported versions

| Version | Supported |
|---|---|
| 0.3.x | yes — fixes land on `main` and ship as the next 0.3 patch release |
| < 0.3 | no — please upgrade |

There are no backport branches.

## Reporting a vulnerability

Please report vulnerabilities **privately** via GitHub's "Report a vulnerability" form:

https://github.com/singhpratech/gpuviewer/security/advisories/new

Do not open a public issue for anything security-sensitive. This is a solo-maintainer
project, so response is best-effort — expect an acknowledgment within a few days and an
honest assessment of severity and timeline after that.

## What ships, and what it touches

gpuviewer is three unprivileged local programs. None opens a network socket, listens on
a TCP/UDP port, or phones anything home.

- **`gpuviewer`** (CLI/TUI) reads GPU telemetry (sysfs/hwmon/fdinfo, NVML via `dlopen`,
  the Windows PDH/DXGI/D3DKMT OS counters, public Metal on macOS) and writes history to a
  local SQLite database.
- **`gpuviewer-tray`** runs the same collector in the background, records the history,
  and serves its live stream to the GUI over a **local** IPC endpoint.
- **`gpuviewer-gui`** reads that stream (or spawns its own collector) and the history
  database.

## The local IPC trust model (tray → GUI)

- **Unix**: a Unix domain socket in a per-user state directory —
  `$XDG_RUNTIME_DIR/gpuviewer`, else `<tmp>/gpuviewer-<uid>`. When something another
  user planted already sits at that shared-temp path (a file, a symlink, their
  directory), the state directory moves to your own data directory
  (`$XDG_DATA_HOME/gpuviewer/run`, else `~/.local/share/gpuviewer/run`) instead of
  failing — a squatter cannot stop the recorder. The directory is created
  `0700`; a pre-existing one that is not owned by you or is not a real directory (a
  symlink) is **refused**, and one of yours with group/world bits is tightened to `0700`
  before use. Every connection's peer is checked with
  `SO_PEERCRED`/`getpeereid`: a different uid is dropped before a byte is sent, in both
  directions (the GUI checks the tray, the tray checks the GUI).
- **Windows**: a named pipe whose server end is owned by the current user's SID; the GUI
  verifies the pipe's owner SID before reading.
- The stream carries the same data `gpuviewer --json` prints. It accepts no commands.

## Files and permissions

- History databases (`history.db`, `-wal`, `-shm`), the recorder lock, the tray's
  instance lock, pid note and launch log are created **owner-only** (`0600`) on Unix, in
  a data directory created `0700`. Lock/pid files are opened with `O_NOFOLLOW` and an
  owner check, so a planted symlink or another user's file is refused rather than
  followed or truncated.
- A `.gpvr` export is a standalone SQLite file meant to be shared. Process command lines
  are **omitted** from it unless `--keep-cmdline` is passed. When kept, they carry the
  capture-time redaction described in the guide — a documented set of patterns
  (`--*token*`/`--password`-style flags, `*_KEY=`-style env assignments, URL userinfo and
  secret query parameters, `Authorization:` headers, mysql-style `-p<pw>`), not a
  guarantee that no secret can ever pass. Review a `.gpvr` before you share it.
- `view` treats a `.gpvr` as untrusted input: it is opened read-only, and malformed or
  out-of-range cells read as "unknown" (a hostile-file mutation suite runs in CI).

## `--on-event` hooks

`--on-event 'CMD'` executes a command you typed — that is the feature. Event fields
reach it as `GPV_EVENT_*` environment variables and as one JSON line on **stdin**; they
are never spliced into the command string. Event titles can contain text that came from
the GPU workload (a process name), so:

- **Unix** (`sh -c`): environment variables are not re-parsed by the shell unless your
  command `eval`s them. Quote them (`"$GPV_EVENT_TITLE"`) as with any untrusted string.
- **Windows** (`cmd /C`): `cmd.exe` expands `%VAR%` *before* parsing, so a crafted
  process name inside `%GPV_EVENT_TITLE%` could inject. gpuviewer therefore strips
  `& | < > ^ % ! ( )` and turns `"` into `'` in every text variable on Windows, and does
  not set `GPV_EVENT_JSON` there (read stdin instead). Prefer
  `powershell -Command "$env:GPV_EVENT_TITLE"` or reading the JSON from stdin.

Reports about `--on-event` are in scope if event data can make it execute something the
user did not write.

## In scope

Parsing bugs in untrusted-ish inputs (sysfs/fdinfo contents, `.gpvr` files opened with
`view`, the IPC stream), the SQLite history layer, the IPC peer checks and file
permissions above, redaction bypasses for the documented patterns, and anything that
escalates beyond the invoking user's privileges.
