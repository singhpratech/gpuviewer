# gpuviewer user guide

The [README](../README.md) is the short version. This page is the long one: every view,
every subcommand, the full key map, where the history lives and how long it is kept.

- [Quick start](#quick-start)
- [Three views on one recording](#three-views-on-one-recording)
- [The task manager](#the-task-manager)
- [What it tells you](#what-it-tells-you)
- [The morning-after digest](#the-morning-after-digest)
- [Sharing an incident: export and view](#sharing-an-incident-export-and-view)
- [The desktop app](#the-desktop-app)
- [The tray](#the-tray)
- [Boot-time recording](#boot-time-recording)
- [Config file](#config-file)
- [Scripting and agents](#scripting-and-agents)
- [Keybinds](#keybinds)
- [Retention and where history lives](#retention-and-where-history-lives)

## Quick start

```sh
gpuviewer                            # live TUI — already recording
gpuviewer demo                       # 8h simulated incident, opens at the throttle onset
gpuviewer report --since 12h         # plain-text digest of your real history
gpuviewer export --since 2h oom.gpvr # shareable incident slice
gpuviewer export --since 01:00 --until 03:00 night.gpvr   # just the incident
gpuviewer view oom.gpvr              # replays anywhere — no GPU required
gpuviewer doctor                     # what this build can see here — paste into bug reports
gpuviewer doctor --capture ~/gpv-cap # what the GPU interfaces answered, as a test fixture (Linux AMD/Intel, macOS, Windows)
gpuviewer about                      # version, license, credits for every open-source project used
gpuviewer --once                     # nvidia-smi-style plain-text snapshot (records nothing)
gpuviewer config                     # where config.toml lives and each key's effective value
gpuviewer-tray                       # keep recording in the background, from the system tray
gpuviewer-gui                        # the desktop app (dashboard, timeline, replay, process records)
```

Time specs for `--since`/`--until` are `30s`, `45m`, `12h`, `7d`, or `HH:MM` (today, or
yesterday if that time has not come yet today; daylight-saving transitions are resolved
on the calendar). The default window is 24h. Subcommands must be the first argument:
`gpuviewer --mock report` fails with "unknown flag: report".

No GPU? `--mock` (also the automatic fallback) runs everything on simulated GPUs. Mock
data is always labeled "(mock data)" and records to a separate database, never your real
history.

**What you need:** nothing beyond your GPU driver. On NVIDIA, gpuviewer reads NVML — the
library inside the driver itself (`libnvidia-ml.so.1` / `nvml.dll`), loaded at run time —
so `nvidia-smi` and the CUDA toolkit are **not** required. AMD and Intel are read from the
kernel's sysfs and fdinfo files. `gpuviewer about` lists every open-source project
gpuviewer is built on, with its license (the same list as the window's About box).

## Three views on one recording

| view | question it answers |
|---|---|
| **Timeline** (`t`) | *"What did the whole night look like?"* — hours of history as solid strips, event markers underneath |
| **Replay** (`r`, or `Enter` on anything) | *"What exactly happened at 02:14?"* — full charts, processes, gauges, story feed at any recorded moment |
| **Live** | *"What is it doing right now?"* — and it is recording the other two views while you watch |

You move between them with single keys: spot the anomaly on the timeline, `Enter` to drill
into replay at that exact column, `Esc` back to live. The cursor line always shows the
nearest recorded event.

The timeline zooms from 1h to 7d (`+`/`-`). Each column is the recorded peak, and time
that was not recorded stays blank, never painted as zero. Time that WAS recorded without
the reading (an integrated GPU has no VRAM) is not a hole: a dim "·" marks its columns, and
a strip with no value at all says why ("recorded, but no vram reading — integrated GPU: no
VRAM — it shares system RAM"; a cause seen only today is labeled "now"). The footer says exactly how much
of the window is real, summing the recorded buckets so a gap between sessions never counts:
"12h (8h recorded)" for a young recording, "6h (2h10m recorded of 6h)" for one with holes
(a "≤" marks a stretch only the 1m tier still holds), "6h (nothing recorded in this 6h)"
for an empty window. When a column is finer than half a
minute (a young recording) the strips read the 10 s buckets, and whenever a column is finer
than the buckets behind it the caption says so ("1 col ≈ <1s · 10s buckets").

<p align="center">
  <img src="assets/timeline.svg" width="920" alt="gpuviewer timeline view: hours of utilization and VRAM history as solid strips with an event lane and time cursor">
</p>

## The task manager

The live view is a full GPU task manager, and every number on it has its "why" next to it
and its history behind it.

- **Process table that remembers.** `j`/`k` select a row (the selection follows the
  process, not the row number, across re-sorts and ticks; a mouse click selects the row
  under the pointer), `S` cycles the sort through every column (mem · gpu (RAM) · util · cpu · host mem · enc · dec · mem bw · pid · user · name · type · runtime · gpu), `R`
  reverses it (unknown values still sort last), `T` nests GPU processes under a GPU-using
  parent (by `ppid`, live), `/` filters by name, command line, user, container or pid, `u`
  merges every GPU's processes into one list. Columns join as the pane widens: `host mem`
  (the process's CPU-side resident memory — never GPU memory) wherever `/proc` is
  readable, and `enc`/`dec` (per-process video engine share, always as a pair) and
  `mem bw` (the process's share of memory BANDWIDTH — NVML's `memUtil`, nvitop's %GMBW —
  never memory used) on NVIDIA under Linux, the one source that attributes them per
  process. The pane widens to fit its default columns on a wide terminal; an enabled
  column that still does not fit is counted in the title ("+2 cols hidden (z widens)"),
  and `z` gives the table the charts' width too. Processes that left
  the GPU this session stay in a **left the GPU** section (`x` toggles it) with when
  they left, whether the process then exited or is still running (leaving the GPU is
  not exiting; the same process re-attaching moves back to the live list), how long
  they were seen and their peak VRAM. A list cut off by the
  pane says "+N more", never stops silently.
- **Per-process lifetime record.** `Space` opens the detail for the selected row: full
  command line, user, container, start time and runtime, first seen and seen-for, VRAM and
  util now and at peak, CPU (100% = one core) and host memory now and at peak, encoder/
  decoder share, parent pid, the signals you sent it from here — and four sparklines with
  their scales stated: VRAM, util, CPU (whole cores) and host memory (0 to its peak) — and
  the **device energy while it ran**. In replay what was never recorded (host memory,
  video, parent) reads "— (not recorded)". `Enter` there jumps to replay at the moment the
  process was first seen.
- **Its environment, opt-in.** `e` in the live detail shows the process's environment
  (nvitop's environment screen) under stricter rules: only YOUR processes — another
  user's is refused even when run as root — only the process the row showed (its start
  time is checked before and after the read), every value the command-line redactor
  would hide replaced with `***` (secret-looking names such as `HF_TOKEN` or
  `*_PASSWORD`, vendor tokens anywhere in a value, URL credentials, webhook paths; each
  value is re-read until nothing more is hidden, and one that never settles is hidden
  whole), and
  read only when you press `e`: it is never recorded, streamed or exported. It is the
  environment the process started with (`/proc/<pid>/environ`), Linux only. The redaction
  is pattern matching, like the command line's — look before you screenshot it.
- **Signals and multi-select.** `K` ends a process and asks before it sends anything;
  its confirm offers only the signals that end one: `i` SIGINT, `y` SIGTERM, `K` SIGKILL.
  The other signals are a separate action, `!` (send a signal…): `h` SIGHUP, `1`
  SIGUSR1, `2` SIGUSR2 (checkpoint), `s` SIGSTOP (pause) and `c` SIGCONT (resume). Both
  go through the same guards (your own process, still the same process; Linux through a
  pidfd). `m` in the list marks rows (a `●` in the gutter); with
  marks, one `K` (or `!`) signals every marked process, each checked on its own, and the notice
  says how many were reached and why any were refused. A pause or resume is noted in
  the process's detail; the "after you sent X" exit narration is kept for signals that
  end a process. Windows offers `TerminateProcess` only.
- **Multi-GPU overview.** `o` shows one card per GPU — util, VRAM, temperature,
  power/limit, fan, clock, process count, LOST/STALE status, and util + VRAM sparklines of
  the last 5 minutes (a collection gap is a blank, never a zero) — plus host CPU and RAM. `0`-`9`
  jump straight to a GPU in any mode.
- **The "why" badge.** The selected GPU's tab says why it is where it is: `THERMAL
  THROTTLE`, `POWER CAP`, `HW SLOWDOWN` (driver facts, shown plainly), or a recent
  inference whose premise still holds — `VRAM pressure (likely)`, `HANG suspected
  (likely)` — or `IDLE — low-power cadence`.
- **Device info panel.** `i` lists everything the driver will say (`↑`/`↓` scroll it
  while it has the focus — `Tab` moves the focus to it — and it says how many lines are
  above and below): PCIe link as
  "Gen4 x8 of Gen4 x16" (width shown, never judged), power limit now vs at startup,
  clocks, P-state, memory-controller busy, ECC, edge/junction/memory temps, voltage, fan
  % and rpm. Every unreadable field is "—", with its per-source reason. When at least
  half of a device's readings are "—" (an Intel iGPU has no hwmon, for one), the live
  dashboard prints the most common reason on a line above the gauges, so the dashes
  explain themselves without pressing `i`.
- **Chart panels.** `v` cycles util·VRAM → power·temp → clocks·fan → engines; `+`/`-`
  zoom the live window from 1m to 1h, backfilled from the 10s rollups once it reaches
  past the in-memory ring (and labeled as such — on a narrow terminal the label shortens
  to "+10s rollups" and moves to the chart's bottom border; the chart's own title, its
  reading and the REPLAY/STALE tag always win the top border). A throttle strip under the chart marks
  throttled time in red, readable-and-quiet time as a dim dot, and unobservable time as
  blank. A series the source did not report is not drawn, and its legend names the same
  cause as the `i` panel in a few words ("GT asleep (RC6)", "needs root (fdinfo)";
  "n/a on this device" only where the device has no such reading, "unavailable (i: why)"
  where several causes are possible); in replay it reads "live only", "no data" (a
  recording gap), or "not recorded" — plus today's cause labeled "now" when the GPU still
  lacks the reading ("not recorded · now needs root (fdinfo)").
- **Quality of life.** `?` shows every key; the mouse selects tabs, story and process
  rows, scrolls both lists and moves the timeline cursor; a story feed longer than its pane
  counts what it hides on its bottom border ("↑ +3 newer · ↓ +12 older", in replay
  "earlier"/"later"); `e` opens a story event with its
  raw evidence and whether it is a fact or a "likely" inference; the footer names the keys
  for whatever is selected; terminals down to 60×16 get a compact layout (smaller ones get
  a short "terminal too small" notice, not a squashed lie);
  `NO_COLOR`/`--color never` move every color's meaning onto bold/dim/reverse.
  `S` only lands on columns the pane is showing; when a sort column is hidden by the
  width (a narrower terminal after the sort was chosen), the title says "column
  off-screen".
- **A fresh install says so.** While the recording is under ten minutes old (or empty),
  replay and the timeline carry a note — "Recorded since HH:MM:SS — history fills in as
  gpuviewer records. Run `gpuviewer demo` to see 8 h of example history." The window app
  shows the same note.
- **About.** The end of the `?` overlay names the version, author, license and
  repository; `gpuviewer about` prints the full credits — every open-source project
  gpuviewer is built on, with its license (the window app's About box and the tray's
  "About gpuviewer" show the same table).

Process rows carry the command line (`python train.py --config big.yaml`), so three
`python` processes are told apart. Values matching a documented set of secret patterns are
redacted at capture, including programs that rewrite their whole command line into argv0
(setproctitle). The full list (`crates/core/src/redact.rs`; a test fails if a pattern
there is missing here):

- **Secret-named flags and variables.** The value of a flag or `KEY=value` whose name
  contains token/secret/pass/pwd/key/auth/credential/private/bearer/cookie/session/
  signature/cert/jwt, or has a `sig`/`pw`/`pat`/`sas`/`otp`/`pin`/`playpath`/`streamid`
  segment (`--hf-token=…`, `--password …`, `GITHUB_PAT=…`, ffmpeg's `-rtmp_playpath …`
  and `-streamid …`), or is ffmpeg's `rtmp_conn` (`-rtmp_conn S:…`) or librtmp's
  `conn`/`jtv` written inside the URL argument (`rtmp://host/app/x conn=S:…` →
  `conn=***`; the whole name only, so `--max-conn 8` stays), including
  `Name: value` header words.
- **Secret-named positional words.** The word after `token`, `secret`, `password`,
  `apikey`, `key` and similar names (`aws configure set aws_secret_access_key X`,
  `gh secret set TOKEN X`).
- **Auth headers and URLs.** The word after an auth scheme (`Bearer`, `Basic`, `Token`,
  `Digest`, `ApiKey`, `OAuth`, `Splunk`, `SSWS`, `Negotiate`, `NTLM`, `HOBA`, `Mutual`,
  `vapid`, `DPoP`, `GNAP`, `PrivateToken`); after an `Authorization:` /
  `Proxy-Authorization:` / `Authorization=` header name (whatever precedes it in the
  word — `X-Authorization:`, `HTTP_AUTHORIZATION=`, `header=`, `;`, `{`, curl's glued
  `-HAuthorization:` — except an option flag's own name: `--authorization=none` is not a
  header, so only its value goes), a scheme NOT in that list is
  redacted together with the word after it (`Authorization: *** ***` — a scheme and a
  credential look alike), URL userinfo (`https://user:pw@host`), secret query parameters,
  and the whole path of a webhook URL on `hooks.slack.com`, `discord.com`,
  `discordapp.com`, `canary.discord.com`, `ptb.discord.com`, `outlook.office.com`,
  `webhook.office.com`, `hooks.zapier.com`, `maker.ifttt.com` or `api.telegram.org`.
- **Streaming keys.** The stream key of a live-streaming URL: the last path segment of
  `rtmp`, `rtmps`, `rtmpe`, `rtmpt`, `rtmpte` and `rtmpts` URLs
  (`ffmpeg … -f flv rtmp://a.rtmp.youtube.com/live2/***`; an application name alone,
  `rtmp://host/live`, stays; a key appended inside the query, as in YouTube's backup
  ingest `rtmp://b.rtmp.youtube.com/live2?backup=1/***`, goes too), the `streamid` (and any secret-named) query value of `srt`
  and `rist` URLs, and bare Twitch keys (`live_` + channel id + key → `live_***`). A URL
  is found wherever it sits in a word: as the value of a `name=value` word (GStreamer's
  `rtmpsink location=rtmp://…/***`, `srtsink uri=srt://…?streamid=***`,
  `--output=rtmp://…/***`), in every output of ffmpeg's tee muxer
  (`rtmp://a/live/***|[f=flv]rtmp://b/app/***`), and behind another URL in the same
  word — nested in its path or query or listed after it
  (`http://proxy/x?u=https://***@github.com/r`, `https://a/x,ftp://***@b/`); a word
  holding more than 32 URLs behind its first has the rest hidden (`…://***`).
- **Tool password flags.** `-p` of `mysql`, `mysqldump`, `mysqladmin`, `mysqlimport`,
  `mysqlshow`, `mariadb`, `mariadb-dump` and `sshpass` (attached too: `-pHUNTER2`);
  `-a` of `redis-cli`/`valkey-cli`; `-U user%pw` of `smbclient`; `curl -u`/`-U`/`--user`/
  `--proxy-user` (attached and `--user=…` too); `wget --password`; `openssl -k`/`-K`
  (`-pass`/`-passin pass:…` fall under the name rule).
- **Login commands.** `-p` of `docker`, `podman`, `nerdctl`, `buildah`, `skopeo`, `helm`
  and `az`, under `login` only (elsewhere `-p` publishes a port); every positional word
  after `login` for `wandb`, `huggingface-cli`, `hf` and `replicate` (`wandb login KEY`);
  and a 40-hex-digit Weights & Biases key after a word naming wandb (`--wandb KEY`; a bare
  40-hex word is usually a git commit and stays).
- **Bare vendor tokens anywhere in a word**, prefix kept (`hf_***`), each only when
  followed by enough token characters that ordinary words stay readable (`sk-learn`,
  `hf_hub`): Hugging Face `hf_`; GitHub `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
  `github_pat_`; OpenAI/Anthropic `sk-`, `sk-proj-`, `sk-ant-`; Stripe `sk_live_`,
  `sk_test_`, `rk_live_`, `rk_test_`; GitLab `glpat-`; Groq `gsk_`; npm `npm_`; PyPI
  `pypi-`; Replicate `r8_`; Google `AIza`; Slack `xoxb-`, `xoxa-`, `xoxp-`, `xapp-`,
  `xoxe-`, `xoxs-`; AWS `AKIA` + exactly 16 upper-case letters/digits; xAI `xai-`;
  Grafana `glsa_`; DigitalOcean `dop_v1_`/`doo_v1_`/`dor_v1_`; SendGrid `SG.….…` keys;
  Telegram bot tokens (`123456:…`); and bare JWTs and JWEs (`eyJ….….…`, three or more
  dotted segments → `eyJ***`).
- **Secrets inside a word.** Secret-named `key=value` pairs anywhere in a word
  (`client=OpenAI(api_key='…')`, an Azure connection string's `AccountKey=…;`) and DSN
  userinfo outside a URL (`app:pw@tcp(db:3306)/x`, `--database=root:pw@host`).
- **Behind an interpreter.** The login rules apply to the program word after `python`,
  `env`, `-m` and similar launchers (`python3 ~/.local/bin/wandb login KEY`).
- **The whole value, including a quoted value with spaces.** A secret value that is one
  argument with spaces is redacted whole, not just its first word: a diceware passphrase
  (`gpg --passphrase 'correct horse battery staple'` → `--passphrase *** *** *** ***`),
  `--password='a b'`, `KEY="Bearer X"` and a header's whole value (`-H 'X-Api-Key: a b'`).
  A glued scheme takes the next word too (`--token=Bearer X` → `--token=*** ***`). Where
  argument boundaries are gone — a `sh -c` script, a name set to a whole command line —
  a value that opens a quote is redacted up to the closing quote (and one ending in a
  backslash-escaped space runs on with it); the rest of the script stays readable
  (`sh -c "HF_TOKEN=… python app.py"` → `sh -c HF_TOKEN=*** python app.py`).
- **Process names** go through the same rules (a program can set its name to its whole
  command line), and `export` re-applies them to every name it copies. A name never
  keeps a home directory: a first word that is an absolute path is reduced to its
  basename (`/home/alice/bin/train` → `train`; NVML cuts a name at 127 bytes, and a cut
  name is replaced by the full argv[0] when `/proc` has it), and the user segment of any
  home-directory path left in a name — `/home/<user>/`, `/Users/<user>/`,
  `C:\Users\<user>\` — becomes `***` (`--cfg /home/***/c.yml`). `export` applies the
  same home rule to event titles and evidence, so a narration quoting an old name, or a
  `history_reset` naming the database path, carries no user name either. Command lines
  keep their paths (an exported file holds none unless `--keep-cmdline`).

It is pattern matching, not a guarantee: a secret in an unrecognized shape passes
through, which is why a `.gpvr` omits command lines unless you ask for them.

<p align="center">
  <img src="assets/process.svg" width="880" alt="gpuviewer process detail popup in replay: the command line, first recorded time and seen-for span, VRAM and util peaks with sparklines, and device energy while it ran" />
</p>

<p align="center">
  <img src="assets/overview.svg" width="880" alt="gpuviewer multi-GPU overview: host CPU and RAM, then one card per GPU with util and VRAM bars, temperature, power against its limit, fan, clock and process count" />
</p>

## What it tells you

Example narrations, in the exact shape the event engine emits them. The tag is the
confidence tier: facts are observed state transitions; inferences always say "likely" in
the sentence itself and carry the raw numbers in an auditable evidence field.

- `[fact]` GPU0 began throttling (thermal) — clocks 2520→1815 MHz
- `[fact]` GPU0 stopped throttling after 1m 31s
- `[likely]` GPU0 VRAM 92% and climbing ~270 MiB/min — likely full in ~8 min (largest holder: python pid 4521)
- `[likely]` GPU0 sat idle 47s while python (pid 4521) stayed attached — likely a dataloader or checkpoint stall
- `[likely]` GPU0: python (pid 4521) likely hung — held 20.1 GiB for 10m 12s with zero GPU activity, process still alive
- `[likely]` ollama (pid 7777) loaded 11.3 GiB but GPU1 is ~idle while its CPU runs hot — likely partial CPU offload (model may not fit in VRAM)
- `[fact]` GPU0 driver reported Xid 79: GPU has fallen off the bus (python pid 4521)
- `[fact]` GPU0 reported 2 new uncorrectable ECC memory errors (3 since driver load)
- `[fact]` GPU0 power limit lowered 450→350 W
- `[likely]` GPU0 PCIe link likely degraded — Gen1 x16 under load for 1m 0s (supports Gen4)
- `[likely]` host likely asleep for 6h 12m (23:58:10–06:10:31) — nothing was recorded; the gap is the machine suspended, not the GPU idle
- `[fact]` collection stalled 42.0s — no frames were taken; the data gap is recorded, last good frame at 02:14:31
- `[fact]` python (pid 4521) left GPU0, freeing 21.3 GiB

Inference thresholds are deliberately conservative — a hang is only narrated after ten
unbroken minutes of held VRAM with zero engine activity, and any break in the premise drops
the claim silently. A degraded PCIe link is only judged while the GPU is busy (links slow
down at idle by design), and only by generation — laptop boards wired x8 report a x16
maximum, so the width is shown but never judged. A confidently-wrong narration is worse
than no narration.

Xid errors are read from the kernel log, which needs `CAP_SYSLOG` where
`kernel.dmesg_restrict=1` (the Ubuntu/Debian default); without it gpuviewer simply records
no Xid events, and `gpuviewer doctor` tells you which case you are in.

## The morning-after digest

Plain text, no ANSI, paste-able into Slack or a bug report:

```console
$ gpuviewer report --since 22:00
gpuviewer report — 2026-06-06 22:00 .. 2026-06-07 08:41 (23 events: 17 facts, 6 inferences)

GPU0 (GeForce RTX 4090): util avg 81% / max 99%, temp max 88°C, mem max 23.3 GiB, throttle buckets 14
GPU1 (Radeon RX 7900 XTX): util avg 12% / max 87%, temp max 71°C, mem max 12.4 GiB, throttle buckets 0
GPU2 (Intel Arc A770 via WDDM): util avg 3% / max 41%, temp max —, mem max 1.1 GiB, throttle not observable on this source

23:41:07  INFO  [fact]    ollama (pid 7777) attached to GPU1, using 11.3 GiB
02:14:31  WARN  [fact]    GPU0 began throttling (thermal) — clocks 2520→1815 MHz
02:14:48  INFO  [likely]  GPU0 sat idle 17s while python (pid 4521) stayed attached — likely a dataloader or checkpoint stall
02:16:02  INFO  [fact]    GPU0 stopped throttling after 1m 31s
03:02:11  WARN  [likely]  GPU0 VRAM 92% and climbing ~270 MiB/min — likely full in ~8 min (largest holder: python pid 4521)
06:58:40  INFO  [fact]    python (pid 4521) left GPU0, freeing 21.3 GiB
```

(An illustration of the format; the numbers are an example, not a measurement.)
"throttle buckets 0" means throttling was readable and never seen. A source that cannot read
the throttle state at all (Windows WDDM, Apple, a board where NVML says NOT_SUPPORTED) says
"throttle not observable on this source" instead: nobody watched, so there is no zero to
report. When only part of the window was observable the line reads "throttle buckets N of M
observable".

`report --json` prints the same digest as one JSON object (`"type":"report"`) for scripts
and dashboards. Per device: `has_samples`, `util_avg_pct`, `util_max_pct`, `temp_max_c`,
`mem_max_bytes`, `throttle_buckets` (`null` when never observable), `throttle_observed_buckets`
and `bucket_s` (60 when the counts are 1-minute buckets, 10 when only 10 s rows cover the
window). Every number is nullable; `null` means unknown, never zero.

## Sharing an incident: export and view

`gpuviewer export --since 01:00 --until 03:00 night.gpvr` writes the window to a `.gpvr`
file. A `.gpvr` is a standalone SQLite database with the same schema as your history, so
`gpuviewer view night.gpvr` replays it on any machine, with no GPU and nothing to import.

A `.gpvr` is made to be shared, so command lines are left out unless you pass
`--keep-cmdline`; redaction at capture is never relied on. An inverted window is refused,
and an existing output file is never overwritten.

## The desktop app

`gpuviewer-gui` is the same flight recorder with a window:

- a live dashboard: per-GPU cards with a why-badge, the "why it's slow" banner with its
  FACT/LIKELY basis, reading tiles, utilization + VRAM over 1m–24h with observed-throttle
  shading and event markers, power/temperature/clock mini charts, a process manager and the
  narrated feed;
- an all-GPUs overview, the timeline, replay of the 10s rollups;
- a per-process record: the whole run, peak VRAM, throttled time, device energy "shared
  with N processes", Rewind, Export .gpvr;
- the report and settings.

The keys follow the TUI: `0`–`9` pick a GPU and `[`/`]` (or ←/→ and `a`/`d` on Live)
step to the previous/next one (in replay ←/→ and `a`/`d` scrub 10 s), Tab moves focus
between the processes and the events, ↑/↓ select in the focused pane while `j`/`k` always
move the process selection and `w`/`s` the event selection, Enter opens (a process's
record, or replay at an event) and so does Space for a process, `/` focuses the process
filter, `S` sorts by the next column and `R` reverses, `x` shows exited processes, `u`
every GPU's processes, `f` cycles the event filter, `e` shows the selected event in full
(kind, FACT or LIKELY, evidence), `i` the GPU's static facts, `p` holds the live chart
where it is (and says so) until `p` again, `q` closes the window, `t`/`r`/`o` open the
timeline, replay and overview (`r` in replay returns to live), and Ctrl+1–4 switch
screens. In replay PgUp/PgDn (`A`/`D`) scrub 5 minutes and Home/End (`g`/`G`) jump to the
oldest/newest recorded moment; on the timeline ←/→ (`a`/`d`) move a cursor, PgUp/PgDn ten
steps, Home/End to the window edges, and Enter replays there. On a process record Enter
rewinds to its first sighting and `e` shows its environment (your own running process,
secrets redacted). `?` lists them all, plus the TUI keys the window does not bind and why
(`T` tree, `m` marks, `!` other signals — the window has them on a process's right-click menu, `c`/`v` chart style, `F2`/`C` column setup, `z` full-width table) —
derived from the TUI's own key map, so a new TUI key without an answer fails a test.
`gpuviewer-gui --about` opens on the About box. The main chart
zooms with Ctrl+wheel (⌘+wheel on macOS; at the cursor) or `+`/`-` (on Live they keep
following now, like the TUI's) — a plain wheel
scrolls the page, and zooms only after a click on the chart — drag selects a span, shift- or
middle-drag pans, and a double-click or Ctrl+0 resets; a window older than this session
reads the recording's rollups. A process row's right-click menu (or **Actions…**, or `K`)
ends a process after a confirm — **Interrupt (SIGINT)**, what Ctrl-C sends, so a Python
job raises `KeyboardInterrupt` and can checkpoint; **SIGTERM**; or **SIGKILL** on Linux
and macOS, TerminateProcess for every choice on Windows (it has no polite signal, and the
confirm says so; the menu also offers SIGHUP, SIGUSR1/2, pause and resume) — refused for a simulated (`--mock`), exited, recycled or foreign process. The confirm states exactly which
guards that row gets: the start-time check only when the row knew its start time.
Below the chart, a details row carries the vendor readings (clocks, PCIe traffic, BAR1,
GTT, ECC, media engines, RC6 …) for the selected GPU — each "—" says why on hover — and in
replay the peaks the recording kept for that bucket (schema v5). On a 4K monitor the OS leaves unscaled,
the interface scales itself (Settings → Automatic scaling, combined with Interface scale).
While the GPUs are quiet the dashboard redraws every few seconds instead of every frame,
and says so under the chart; nothing is dropped.

It reads the recording read-only. Recording is the tray's job, so it starts
`gpuviewer-tray` if it is not running; closing the window never stops the recorder
(`--no-tray` makes the window record instead). Live data comes from ONE collector: while
a tray of the same flavor (real or simulated) and the same history database runs, the
window subscribes to the tray's local stream — the same NDJSON as `gpuviewer --json` —
instead of polling the GPUs a second time. With no matching tray (its first seconds,
`--no-tray`, another user's endpoint) it runs its own `gpuviewer --json` child and
switches to the tray's stream once one appears; the header says which source is live. If
its own child dies, a banner names the cause and the restart time, and the child is
restarted with a backoff. Unavailable readings render "—" with the reason on hover.

It ships in every release archive and package. The Linux menu entry, the AppImage's
default, and the Windows Start-menu shortcut all open it (try `gpuviewer-gui --mock`). So
far it has run on Linux only; the Windows and macOS builds are compiled and tested in CI
but have not been run on a desktop yet.

<p align="center">
  <img src="assets/gui-overview.png" width="880" alt="gpuviewer-gui all-GPUs overview on simulated GPUs" />
</p>

## The tray

`gpuviewer-tray` puts the recorder in your system tray. Closing a gpuviewer window no
longer stops the recording; only the tray's right-click **Quit** does (a clean stop — the
recording's tail and its stop mark are written).

- The icon's color shows the GPUs' state (idle, busy, throttling, lost, unknown).
- The tooltip lists util/VRAM/temperature per GPU ("—" for an unreadable value, never 0).
- Left-click opens `gpuviewer-gui` when it is installed (else the TUI in a terminal), where
  replay reads the tray's recording.
- The menu has Pause/Resume recording and a "Start at login" checkbox (Linux autostart
  entry, macOS LaunchAgent, Windows HKCU Run); `gpuviewer-tray --autostart on|off|status`
  does the same from a shell.
- "About gpuviewer" opens the window app's About box (`gpuviewer-gui --about`); without
  the window app, the tooltip names the version, author, license and repository and the
  full credits go to the tray's log (`gpuviewer about` prints them too).

It supervises `gpuviewer --json` as a child, so it is the same recorder, lock and
clean-shutdown path as the TUI. While the tray records, a gpuviewer you start does not
compete for the history file: it runs live-only and says "recorded by gpuviewer-tray". If
a gpuviewer was recording before the tray started, the tray takes over within about a
second of it exiting. Linux needs a StatusNotifierItem host — KDE, Cinnamon, or GNOME with
the AppIndicator extension.

## Boot-time recording

"Always-on" means by virtue of normal use; there is deliberately no daemon. If you want
the recording running from login instead, use the tray's "Start at login", or run the
headless stream under a systemd user unit. A ready-made example with mild, GPU-safe
hardening (and a comment explaining every directive) ships at
[`packaging/gpuviewer.service`](packaging/gpuviewer.service):
`systemctl --user enable --now gpuviewer.service`.

The per-database instance lock makes this safe alongside the interactive TUI: while the
unit holds the recording, a TUI you open by hand runs live-only (and says so), and
`report`/replay/`view` read the same history concurrently.

## Config file

Flags you retype every launch can live in `config.toml` (Linux
`$XDG_CONFIG_HOME/gpuviewer/` else `~/.config/gpuviewer/`, macOS
`~/Library/Application Support/gpuviewer/`, Windows `%APPDATA%\gpuviewer\`):

```toml
interval_ms = 1000
chart_style = "solid"      # or "braille"
story_filter = "warnings"  # "all" | "warnings" | "facts"
mouse = true
color = "auto"             # "auto" | "always" | "never" (auto honors NO_COLOR)
no_backoff = false
pcie_throughput = false    # true = --pcie-throughput (NVIDIA PCIe TX/RX, ~40 ms/GPU/tick)
process_columns = "pid,name,mem,util,cpu,runtime"   # shown columns, in order
chart_panels = "util_vram,power_temp"               # the panels `v` cycles
```

Command-line flags win over the file. An unknown key or bad value is a warning, never a
failed start; `gpuviewer config` prints the effective values and where each came from.

**Setup screen.** `F2` (or `C`) in live or replay opens it, like nvtop's: `↑` `↓` move,
`Space` shows or hides a process column or a chart panel, `[` / `]` move the row, and
`Esc` / `F2` close it and write `process_columns` / `chart_panels` into `config.toml`
— only those two lines change; comments and every other key stay as they were. The
name column always shows, one chart panel always stays on, and a column still appears
only where it can carry data (`gpu` in the all-GPUs list, `user`/`runtime` live,
`host_mem`/`enc`/`dec`/`mem_bw`/`gpu_sysmem` when the source reports them). `gpu_sysmem` is an
integrated GPU's per-process memory in system RAM (Intel fdinfo `system0`, kernel 6.8+;
xe `system` + `gtt`) — its own column, never counted as VRAM.

**One file for both apps.** The desktop app keeps its settings in the same
`config.toml`, as `gui_*` keys (`gui_theme`, `gui_interval_ms`, `gui_ui_scale`, …),
edited in place the same way. A `gui.conf` from an earlier version is copied in once
and renamed `gui.conf.migrated`.

## Scripting and agents

One NDJSON frame per tick plus that tick's narrated events, every metric nullable,
versioned and conformance-tested:

```sh
gpuviewer --json --once              # one frame + its events to stdout, then exit 0
gpuviewer --json                     # a stream; `| head` is a clean shutdown
```

The stream contract — frames *and* events in one timestamped stream, JSON Schema, written
compatibility promise — is [`spec/ndjson-v1.md`](spec/ndjson-v1.md). Events can also
drive your own plumbing: `--on-event 'CMD'` runs a command per event with `GPV_EVENT_*` in
the environment (capped at 60 spawns a minute), e.g.
`--on-event 'curl -s -d "$GPV_EVENT_TITLE" ntfy.sh/mytopic'`.

## Keybinds

Every navigation key has a letter alias — Mac laptops have no `PgUp`/`PgDn`/`Home`/`End`
and terminals tend to eat the `Fn`+arrow substitutes. One rule across all modes:
`w`/`a`/`s`/`d` mirror the arrows, `A`/`D` (shifted) mirror `PgUp`/`PgDn`, `g`/`G`
mirror `Home`/`End`.

`?` opens the full key map in any mode. Overlays take keys first, in the order help →
process detail → process filter → the mode underneath, and `Esc` closes the top overlay
instead of quitting.

| Live | |
|---|---|
| `q` / `Esc` | quit (`Esc` first closes the info panel / clears a process filter) |
| `←` `→` / `a` `d` / `[` `]` | switch device |
| `Tab` / `Shift-Tab` | move focus: process list → story feed → info panel (while open); the focused pane's title carries `▸` |
| `↑` `↓` | move the selection in the focused pane — the process list by default, like nvtop/htop and the GUI |
| `0`–`9` | jump to GPU N (the number on its tab) |
| `o` | multi-GPU overview (`↑` `↓` / `j` `k` select, `Enter` opens, `o` / `Esc` close) |
| `i` | device info panel — opens focused; `↑↓` (or the wheel over it) scroll every reading and every "—" reason; `Tab` / `⇧Tab` cycle focus through it |
| `p` | pause/resume collection |
| `w` `s` (any focus), or `↑` `↓` with the story focused | select a story-feed event |
| `Enter` | story focused: replay at the selected event; processes focused: the process detail |
| `e` | event detail: kind, fact vs likely inference, and the raw evidence (`Enter` replays from it) |
| `r` | replay at the newest recorded moment |
| `t` | timeline overview |
| `v` | chart panels: util·VRAM · power·temp · clocks·fan · engines (the ones the setup screen left on) |
| `F2` / `C` | setup screen: process columns (show, hide, order) and chart panels — saved to `config.toml` |
| `+` / `-` | live chart window narrower / wider (1m · 5m · 15m · 1h) |
| `c` | chart style: braille ↔ solid |
| `f` | story filter: all · warnings+ · facts only |
| `?` | help overlay |
| `Ctrl-C` | quit (any mode) |

| Processes (live and replay) | |
|---|---|
| `↑` `↓` (processes focused) / `j` `k` (any focus) | select a process row |
| `S` | sort: mem · util · cpu · host mem · enc · dec · pid · user · name · runtime · gpu |
| `R` | reverse the sort direction (unknown values stay last) |
| `T` | process tree by parent pid (live) |
| `m` | mark / unmark the selected live process for one `K` (a `●` in the gutter; `Esc` clears the marks) |
| `!` | send a signal… to the selected (or every marked) live process — a separate prompt from `K`'s, with `h` (SIGHUP) · `1` (SIGUSR1) · `2` (SIGUSR2) · `s` (SIGSTOP, pause: it keeps its GPU memory) · `c` (SIGCONT, resume); any other key cancels. The same guards as `K`; unix only (Windows has no signals) |
| `K` | end the selected (or every marked) live process — confirm with `i` (SIGINT, what Ctrl-C sends: Python raises `KeyboardInterrupt`), `y` (SIGTERM) or `K` (SIGKILL); the confirm offers nothing that does not end it, and any other key cancels. Only your own processes; refused for a simulated `--mock` row (its pid is invented) and if the pid now belongs to a different process. Linux signals through a pidfd, so a recycled pid can never be hit; Windows ends it with `TerminateProcess` (it has no SIGTERM); macOS checks the start time, then signals by pid (the notice says a tiny reuse window remained) |
| `/` | filter (name, command line, user, container, pid); `Enter` keeps it (and selects the first match when the selection was filtered away), `Esc` clears it. Re-opening `/` shows the old text selected: typing replaces it, `Backspace` clears it, `→` keeps it |
| `z` | process table full width (the charts' column too) — every enabled column; `z` again restores |
| `Space` | process detail; `Enter` there rewinds to its first sighting, `e` shows its environment (live, your own processes, redacted), `Esc` closes |
| `x` | show/hide processes that left the GPU (live) |
| `u` | all GPUs' processes in one list |
| mouse wheel / click | move the selection / select the row under the pointer |

| Replay | |
|---|---|
| `Esc` / `r` | back to live (inert in `view` — a file has no live mode behind it) |
| `←` `→` / `a` `d` | scrub 10s |
| `PgUp` / `PgDn` / `A` / `D` | scrub 5m |
| `Home` / `g` | oldest recorded moment |
| `End` / `G` | newest recorded moment |
| `Tab` / `Shift-Tab` | focus the process list → the story feed → the info panel (while open) |
| `↑` `↓` (focused pane) / `w` `s` (story) then `Enter` | jump to the selected event (`Enter` on a process opens its detail) |
| `e` | event detail with raw evidence (`Enter` seeks to it) |
| `[` `]` / `0`–`9` / `i` / `v` | switch GPU · jump to GPU · info panel · chart panels |
| `t` / `c` / `f` | timeline · chart style · story filter |

| Timeline | |
|---|---|
| `t` / `Esc` | back to live (to the pinned replay in `view` — a file has no live mode) |
| `+` / `-` | zoom: 1h · 3h · 6h · 12h · 24h · 48h · 7d |
| `←` `→` / `a` `d` | move the time cursor (footer shows the nearest event) |
| `PgUp` / `PgDn` / `A` / `D` | jump 10 columns |
| `Home` / `End` / `g` / `G` | window edges |
| `Tab` / `Shift-Tab` / `[` `]` / `0`–`9` | switch device (the timeline has no panes to focus) |
| `Enter` | **drill into replay at the cursor** |
| click / wheel | move the time cursor |

## Retention and where history lives

| | granularity | kept for |
|---|---|---|
| recent past | 10s rollups, per-process rows | 48 hours |
| long tail | 1m rollups | 30 days |
| event log | every event | 30 days |

Raw 1 Hz samples never touch disk; the live window rides in RAM rings. The recorder
prunes roughly hourly.

**Disk use.** Measured by recording one synthetic day through the real recorder (one
frame per 10 s per GPU, ~60–110-character command lines, SQLite's own page accounting —
`crates/history/tests/db_growth.rs`; your numbers move with process count and command-line
length):

| setup | written per day | steady state (48 h detail + 30 d long tail) |
|---|---|---|
| 1 GPU, 6 processes | ~10 MiB | ~26 MiB |
| 4 GPUs, 4 processes each | ~29 MiB | ~79 MiB |
| 16 GPUs, 4 processes each | ~116 MiB | ~315 MiB |

About 85% of that is the 10 s per-process rows, at ~180 bytes per process per 10 s
(indexes included), so the file grows linearly with how many processes hold a GPU:
16 GPUs with 50 processes each would hold ~2.4 GiB at steady state. That is the scale
at which a compact process encoding (interning the repeated name/container/command line,
roughly halving a row) would pay for itself — a schema change deliberately not made
for typical setups, where the cost above is modest.

**Its own cost on an idle machine.** Measured with `tools/bench-idle.sh` (the recorder,
`gpuviewer --json` as the tray runs it, against the parked simulation
`GPV_MOCK_SCENARIO=idle`, recording on, release build, Linux x86_64; CPU from
`/proc/<pid>/stat`, peak RSS = `VmHWM`), 300 s run on 2026-12-09:

| phase | CPU (% of one core) | peak RSS |
|---|---|---|
| first 60 s (1 s cadence, before the backoff engages) | 0.05% | 6.3 MiB |
| steady state (idle backoff, 5 s cadence) | 0.03% | 6.3 MiB |

These are the collector's and recorder's own costs over three simulated GPUs. A real
backend adds its driver calls on top (NVML's PCIe-throughput calls alone block ~20 ms
each, which is why they are not polled by default — `--pcie-throughput` or
`pcie_throughput = true` opts in, costing ~40 ms of blocking per NVIDIA GPU per tick for TX
plus RX; without it the readings show "off unless --pcie-throughput"), and the idle backoff
divides that cost by five as well. On real GPUs (an RTX 4090 Laptop + Intel iGPU) the same
recorder measured 1.6–2.0% of a core at the 1 s cadence and 0.35–0.89% over the following
240 s (two runs; the lower one is when the backoff engaged), about 25 MiB peak RSS —
per-tick percentiles, a 75-minute soak of the whole stack, the scale run and why the
backoff does not always engage on that laptop are in [performance.md](performance.md).
`GPV_BENCH_REAL=1 tools/bench-idle.sh 300` runs the same measurement against your
hardware.

**Writes never stall collection.** SQLite writes run on a dedicated writer thread fed by a
bounded queue. If the disk cannot keep up, the queue sheds its OLDEST pending per-process
rows first (device rollups and events are kept), and the recording says so: a
`recording_degraded` event when the writer falls behind and another when it catches up,
each with the number of rows dropped. On shutdown the writer is drained before the
`recording_stopped` mark is written, and the mark states whether the tail landed.

| | default `history.db` location |
|---|---|
| Linux | `$XDG_DATA_HOME/gpuviewer` → `~/.local/share/gpuviewer` |
| macOS | `~/Library/Application Support/gpuviewer` |
| Windows | `%LOCALAPPDATA%\gpuviewer` |

`--db` overrides it, `--no-persist` disables recording for the session (replay and the
timeline still read history already on disk, read-only — the default file, or `--db`).
`--mock` records to `history-mock.db` and `demo` to `history-demo.db` — your real
history is never polluted by simulations, and recording the wrong flavour into a database
is refused before a single row lands. One recorder owns a database at a time (an exclusive
lock on `<db>.lock`); a second gpuviewer opened by hand runs live-only and says so.

A history file that is provably corrupt is renamed aside to `*.corrupt-<secs>` (never
deleted) and a fresh one is started, with a `history_reset` event so the gap is explained.
A file that is merely unwritable, busy, on a full disk, or from a newer gpuviewer is never
touched: gpuviewer runs live-only and says why on stderr.
