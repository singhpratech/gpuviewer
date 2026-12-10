# gpuviewer training manual

Short animated walkthroughs of what is what in gpuviewer — the desktop app, the
terminal UI and the tray recorder. Each section says what the feature is, why it
matters, and which keys or clicks drive it, followed by the GIF.

Every frame comes from the real app code running on **simulated data**. The GUI
frames are iced snapshots of `gpuviewer-gui` driven through its own messages (clicks
hit the widget under the pointer, the wheel and drags go through the chart's own
handler). The TUI frames are buffers from the real `ui::render`, driven by its key
handler. The tray frames use the tray's real icon pixels, tooltip and menu text. No
frame shows a real machine's processes, host name or command lines. The only things
added afterwards are the pointer, the click ring, the caption bar and the key cap.
How to regenerate them is under [Regenerating](#regenerating).

Because the data is simulated, everything here is labeled `(mock)` / "Simulated data",
exactly as the app labels it. Ending a simulated process is refused, so the confirm
step is shown the way a real process gets it (see [End a process](#end-a-process)).

**Desktop app (`gpuviewer-gui`)**
[Live chart & legend](#live-chart--legend-chips) ·
[Hover values](#hover-values) ·
[Sparklines](#sparkline-strip) ·
[Device rail](#device-rail) ·
[Processes & events drawer](#processes--events-drawer) ·
[Sort, filter, record](#sort-filter-and-the-process-record) ·
[End a process](#end-a-process) ·
[Zoom & pan](#zoom-and-pan) ·
[The why pill](#the-why-pill) ·
[Timeline](#timeline) ·
[Replay](#replay) ·
[Overview](#all-gpus-overview) ·
[Settings](#settings) ·
[About & shortcuts](#about--shortcuts)

**Terminal (`gpuviewer`)**
[Live dashboard](#live-dashboard) ·
[Process keys](#process-keys) ·
[Story feed](#story-feed--event-popup) ·
[Replay](#replay-1) ·
[Timeline](#timeline-1) ·
[Overview](#multi-gpu-overview) ·
[Help & setup](#help--setup)

**Tray (`gpuviewer-tray`)**
[Tray menu](#tray-menu)

---

## Desktop app

### Live chart & legend chips

**What it is.** One large chart plots every reading of the selected GPU: utilization,
VRAM, power, temperature, clock and fan, each on its own scale. The chips above it
are the legend *and* the current readings, with context (the limit, the slowdown
temperature, the VRAM trend). All series start switched on.

**Why it matters.** You see how the readings move together. Power at its limit,
temperature at the slowdown line, clocks dropping: that is the explanation, on one
chart.

**Keys / clicks.** Click a chip to hide or show its series. A reading this GPU does
not report shows "—"; hover it to see why.

![Clicking the Temp and Power chips hides and restores those series](gui-legend.gif)

### Hover values

**What it is.** Move the pointer over the chart and a readout lists every series'
value at that moment, with a dot on each line.

**Why it matters.** You get exact numbers at any point in the window without leaving
the chart.

**Keys / clicks.** Just hover.

![The hover readout following the pointer along the chart](gui-hover.gif)

### Sparkline strip

**What it is.** Under the main chart is a row of small tiles, one per reading.

**Why it matters.** Promoting a tile turns the main chart into that one reading at
full size, for example temperature against its slowdown line or power against its limit.

**Keys / clicks.** Click a tile to promote it. Click another tile to switch to that
reading. Click the promoted tile again to bring every series back.

![Promoting the Temperature, then the Power tile, and going back](gui-sparklines.gif)

### Device rail

**What it is.** The column on the left has one card per GPU with its key readings
and a badge saying what limits it.

**Why it matters.** On a multi-GPU box you can see which card is in trouble without
opening each one. Collapsing the rail gives the chart more room.

**Keys / clicks.** Click the chevron to collapse the rail. The collapsed rail shows
a chip per GPU with its utilization and a status dot, and clicking a chip opens the
rail on that GPU. Click a card to switch GPU. `0`–`9` pick a GPU by its index, and
`[` / `]` step through them. Below 900 px wide the rail collapses on its own.

![Collapsing the rail, opening it from a collapsed chip, switching GPU](gui-rail.gif)

### Processes & events drawer

**What it is.** The drawer under the chart has the processes on this GPU (running
and those that left the GPU — exited, or still running without it) and *What happened*, the narrated event feed. Each event is
marked **FACT** (the driver said so) or **LIKELY** (an inference, with its evidence
on hover).

**Why it matters.** The feed tells you what changed and why, in sentences, so you
don't have to read it off the graphs.

**Keys / clicks.** The *Running* / *Left the GPU* tabs switch the list. *All* /
*Warnings* / *Facts* filter the feed. Click the drawer's title to fold it to a
one-line summary; the app remembers the choice. `Tab` moves keyboard focus between
processes and events.

![The drawer: process list, exited tab, the event feed and its filter, folding](gui-drawer.gif)

### Sort, filter and the process record

**What it is.** The process table sorts by any column and filters by name, user,
container or command. Opening a row shows its **process record**: the whole recorded
run, peak VRAM, mean utilization, time spent throttled, device energy while it ran,
and the gaps where nothing was recorded.

**Why it matters.** "What was that job doing at 3 a.m.?" is answered by its record,
even after the process has exited.

**Keys / clicks.** Click a column header to sort (click again to reverse). Type in
the filter box (`Esc` clears it). Click a row to select it, then double-click or
press `Enter` to open its record. `j` / `k` select from the keyboard.

![Sorting, filtering, opening the process record and going back](gui-processes.gif)

### End a process

**What it is.** *Actions…* (or right-clicking a row) offers *Interrupt (SIGINT)*,
*End process (SIGTERM)* and *Force kill (SIGKILL)*; Windows offers one *End process*.
Every one asks first. The confirm dialog names the process, its pid and owner, and
the checks that run before anything is sent: the pid must still be the same process
(by start time), it must be yours, and on Linux the signal goes through a pidfd so it
cannot reach a recycled pid.

**Why it matters.** You can stop a runaway job from the same place you spotted it,
and a stale row never sends a signal to the wrong process.

**Keys / clicks.** Select a row, then *Actions…* or right-click. In the confirm,
`i` = SIGINT, `y` = SIGTERM, `K` = SIGKILL, `Enter` = the highlighted choice, and any
other key or *Cancel* cancels. A simulated process (`--mock`) is refused outright,
and the GIF shows that refusal. The confirm frame is the real dialog rendered for
that row, as a real process would get it. Only *Cancel* was pressed.

![Selecting a process, the menu, the refusal for a simulated process, the confirm dialog](gui-end-process.gif)

### Zoom and pan

**What it is.** The main chart zooms and pans, and reaches back into the recording
when you go past the live buffer.

**Why it matters.** You can go from a 1-hour view to the exact 30 seconds where the
clock dropped.

**Keys / clicks.** The wheel zooms in and out at the pointer. Drag across the chart
to show exactly that range. `Shift`-drag (or middle-drag) pans. Double-click or
`Ctrl+0` resets. `+` / `−` zoom from the keyboard, and the *1m … 24h* buttons pick a
preset range.

![Wheel zoom, drag-select, Shift-drag pan, double-click reset](gui-zoom.gif)

### The why pill

**What it is.** The pill next to the GPU's name says what limits it right now, for
example "Thermal throttling since 09:24:48", and whether that is a **FACT** or
**LIKELY**. *Rewind to onset →* opens replay at the moment it started.

**Why it matters.** It answers "why is it slow?" directly, and one click shows you
how it started.

**Keys / clicks.** Click *Rewind to onset →*. In replay the pill shows what was
recorded: how many of the 10-second bucket's frames had a throttle bit set.

In this demo the recording and the live feed come from two separate simulations, so
the bucket at the live onset happens to be clear. The GIF steps 10 s back, to the
nearest recorded throttling. On a real machine both come from the same collector.

![The why pill, its FACT label, rewinding to the onset, recorded throttle bits](gui-why.gif)

### Timeline

**What it is.** Hours to days of recorded history for every GPU, with an event lane
on top. Stretches that were not recorded are left blank, never drawn as zero.

**Why it matters.** This is the view for "scroll back to 02:14 and see why the run
stalled": you can find the bad stretch across a whole night.

**Keys / clicks.** Open it with the *Timeline* tab, `t` or `Ctrl+2`. *1h … 7d* set the
zoom; *← earlier* / *later →* / *now* move the window. Click any moment on a strip to
open replay there.

![Opening the timeline, zooming out and back, drilling into replay](gui-timeline.gif)

### Replay

**What it is.** The dashboard at one recorded moment: every pane as it was, from
10-second rollups. The *REPLAY* label stays on screen the whole time.

**Why it matters.** You can inspect a past incident the same way you inspect the
present.

**Keys / clicks.** *−1m* / *−10s* / *+10s* / *+1m* step, *← event* / *event →* jump
between recorded events, and clicking the chart moves the cursor there (← / → step
10 s from the keyboard). *Back to live* (or `Esc`) returns. Open replay with the
*Replay* tab, `r` or `Ctrl+3`.

![Stepping through a recording, jumping to an event, clicking the chart, back to live](gui-replay.gif)

### All-GPUs overview

**What it is.** One card per GPU with its readings, the why badge and the last five
minutes of utilization.

**Why it matters.** On a many-GPU machine this is the view to scan before you open
any single dashboard.

**Keys / clicks.** *All GPUs overview* in the rail, or `o`. Click a card to open
that GPU's dashboard.

![Opening the overview and a GPU's dashboard from it](gui-overview.gif)

### Settings

**What it is.** Theme, memory and temperature units, refresh interval, interface
scale, automatic scaling, and whether the tray keeps recording when the window
closes and starts at login. Every setting has a sentence explaining it.

**Why it matters.** It all lives in one file, and the screen tells you where that
file is.

**Keys / clicks.** The gear button or `Ctrl+,` (`Cmd+,` on macOS). *Done* or `Esc`
goes back.

![Switching to the light theme, °F and back, then Done](gui-settings.gif)

### About & shortcuts

**What it is.** The About box (version, author, license, links, and every
open-source project gpuviewer is built on) and the keyboard shortcut list.

**Why it matters.** Every key is listed in one place. The keys match the TUI's
wherever the two overlap.

**Keys / clicks.** Click the logo or press `F1` for About. Press `?` for shortcuts.
`Esc` closes either one.

![The About box and the shortcut list](gui-about.gif)

---

## Terminal

### Live dashboard

**What it is.** `gpuviewer` in a terminal: one tab per GPU, utilization and VRAM
charts with the throttle strip, power/temperature/fan gauges, the process pane, and
the story feed ("what changed and why").

**Why it matters.** It works over SSH, needs no display server, and records the
same history as the desktop app.

**Keys.** `←` / `→` (or `a` / `d`, `[` / `]`) switch GPU, and `0`–`9` jump to a tab
chip. `c` toggles braille/solid charts, `v` cycles the chart panels, `+` / `-` narrow
or widen the window. `i` opens the device info panel, which also explains why any
reading is absent. `p` pauses, `q` quits.

![The terminal dashboard: switching GPU, chart style and panels, zoom, info panel](tui-live.gif)

### Process keys

**What it is.** The process pane, driven from the keyboard.

**Why it matters.** It covers what you use nvtop/htop for (select, sort, filter,
detail, end a process) and adds a per-process run record.

**Keys.** `j` / `k` (or `↑` / `↓`) select, `S` cycles the sort column and `R`
reverses it, `/` starts a filter (`Enter` keeps it, `Esc` clears it). `Space` opens
the detail: seen for, peak VRAM, device energy while it ran. `x` shows processes
that left the GPU (and whether each is still running), `u` lists every GPU's processes together, `T` shows the parent
tree. `m` marks rows for one `K`. `K` ends **your** selected (or marked) process after a
confirm in the footer: `i` SIGINT, `y` SIGTERM, `K` SIGKILL, any other key cancels. The
other signals (SIGHUP, SIGUSR1/2, SIGSTOP, SIGCONT) are a separate action, `!`. On simulated data `K` is refused;
the confirm frame shows the footer as a real process gets it, and the only key sent
is `Esc`, which sends nothing.

![Selecting, sorting, filtering, the detail popup, and K with its confirm](tui-processes.gif)

### Story feed & event popup

**What it is.** The story pane narrates the session. Facts are stated plainly,
inferences start with "likely", and warnings carry ⚠.

**Why it matters.** Every sentence can be expanded to the raw evidence behind it,
so no narration has to be taken on trust.

**Keys.** `Tab` gives the arrows to the story (▸ marks the focused pane), `↑` / `↓`
or `w` / `s` select an event, `e` opens it (kind, FACT or LIKELY, raw evidence),
`Enter` replays the recording at that event. `f` filters the feed.

![Focusing the story, opening an event's evidence, replaying at it](tui-story.gif)

### Replay

**What it is.** The terminal's scroll-back: the recording at one moment, in 10-second
rollups (kept for 48 hours).

**Why it matters.** You can check what happened overnight without leaving the
terminal.

**Keys.** `r` opens it at the newest recording. `←` / `→` (or `a` / `d`) scrub 10 s,
`A` / `D` (PgUp/PgDn) scrub 5 minutes, `g` / `G` (Home/End) jump to the oldest /
newest recording. `Esc` or `r` goes back to live.

![Opening replay, scrubbing, jumping to the ends, back to live](tui-replay.gif)

### Timeline

**What it is.** Hours to days per screen, one strip per GPU and an event lane. Time
that was not recorded stays blank.

**Why it matters.** You can find the bad stretch fast and then drill into it.

**Keys.** `t` opens it. `+` / `-` zoom (1 h … 7 d), `←` / `→` move the cursor one
column, `A` / `D` ten, `Enter` drills into replay at the cursor, `t` / `Esc` go
back.

![Opening the timeline, zooming, moving the cursor, drilling into replay](tui-timeline.gif)

### Multi-GPU overview

**What it is.** One card per GPU with the why badge, plus a host CPU and RAM line.

**Why it matters.** You see every GPU at once.

**Keys.** `o` opens it, `↑` / `↓` select, `Enter` opens that GPU's dashboard, and
`o` / `Esc` close it. `Esc` never quits from the overview.

![Opening the overview and a GPU from it](tui-overview.gif)

### Help & setup

**What it is.** `?` lists every key by mode. It is the same list as the
[user guide](../guide.md). `F2` (or `C`) opens setup: show, hide and reorder the process
columns and chart panels.

**Why it matters.** Every key can be found from inside the app, and setup lets you
choose which columns and panels appear.

**Keys.** `?` opens help, `↓` / `↑` scroll it, `Esc` closes it. In setup, `↑` / `↓`
move, `Space` / `Enter` show or hide, `[` / `]` reorder, and `Esc` closes and saves
to `config.toml`.

![The help overlay, then the setup screen hiding and showing a column](tui-help.gif)

---

## Tray

### Tray menu

**What it is.** `gpuviewer-tray` is the background recorder. It supervises a
`gpuviewer --json` child that records history while you work, and it serves the live
stream to any open viewer. Its icon color shows the state, its tooltip shows every
GPU at a glance, and its menu opens the app, pauses recording, toggles start at
login, or quits.

**Why it matters.** You can only scroll back to 02:14 if something was recording at
02:14. The tray is that recorder.

**Clicks.** Hover the icon for the tooltip. Click it (right-click on some desktops)
for the menu. *Open gpuviewer* starts the desktop app, or the TUI in a terminal if
the app isn't installed. *Pause recording* keeps the live view and writes nothing.
*Start at login* adds the login entry. *Quit* stops recording cleanly with a stop
mark.

The menu and tooltip are drawn by your desktop, so these are still frames. The
icon pixels, the headline, the tooltip lines and the menu labels are the tray's own,
taken from a real `gpuviewer --json --mock` run; the panel around them is a neutral
placeholder.

![The tray icon, its tooltip, the icon states, and the menu items](tray-menu.gif)

---

## Regenerating

The GIFs are reproducible from the source tree (Pillow and ffmpeg needed):

```sh
# 1. Render the frames (written to target/manual-frames/<reel>/).
ICED_TEST_BACKEND=tiny-skia cargo test -p gpuviewer-gui -- --ignored --exact manual::manual_frames
cargo test -p gpuviewer-tui --bin gpuviewer -- --ignored --exact manual::manual_frames
cargo build -p gpuviewer-tui
cargo test -p gpuviewer-tray -- --ignored --exact manual::manual_frames

# 2. Compose pointer, captions and key caps; encode palette-optimized GIFs.
python3 tools/make-manual.py target/manual-frames docs/manual
```

`GPV_MANUAL_ONLY=gui-zoom,tui-help` renders only the named reels. The generators fail
if any frame's text contains this machine's user name, home directory or host name,
and `make-manual.py` fails if a GIF is over 2.5 MB or loses a frame in encoding.
