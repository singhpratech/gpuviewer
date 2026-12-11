# Installing gpuviewer

gpuviewer is three programs that share one history database. Every install channel
below gives you all three (from 0.3 on):

| Program | What it is |
|---|---|
| `gpuviewer` | the command line and terminal UI: live view, rewind, `report`, `export`, `view`, `doctor` |
| `gpuviewer-gui` | the desktop window app |
| `gpuviewer-tray` | the background recorder in the system tray / menu bar. It keeps recording after you close everything else; "Start at login" is in its menu |

The database has exactly one recorder at a time. Whichever program starts first records,
and the others say so instead of recording twice.

Prebuilt binaries are published on [GitHub Releases](https://github.com/singhpratech/gpuviewer/releases).
They are **not code-signed**: signing costs (Apple Developer ID, Windows certificates)
are not justified yet. Integrity is covered instead by per-target `SHA256SUMS-<target>`
files plus GitHub build-provenance attestations on every artifact
([verify](#verify-what-you-downloaded)). Prebuilt binaries cover Linux x86_64 and ARM64,
Windows x86_64 and ARM64, and macOS on Apple Silicon; Intel Macs (Homebrew does it for
you) and other architectures [build from source](#build-from-source-always-works). How far each platform
has been checked on real hardware is in the README's
[platform table](../../README.md#platform-support).

| Channel | Platforms | Command |
|---|---|---|
| [Homebrew](#homebrew-macos-and-linux) | macOS (Apple Silicon, Intel from source), Linux x86_64 | `brew install singhpratech/tap/gpuviewer` |
| [One-line script](#one-line-install) | Linux x86_64, macOS Apple Silicon, Windows x86_64 | `curl … install.sh \| sh` / `irm … install.ps1 \| iex` |
| [.deb / .rpm](#linux-x86_64-and-arm64-glibc-235-or-newer) | Debian/Ubuntu, Fedora/RHEL family | `sudo apt install ./gpuviewer_<ver>-1_amd64.deb` (`_arm64` on ARM) |
| [AppImage](#appimage) | any x86_64 or ARM64 Linux with glibc ≥ 2.35 | `./gpuviewer-<ver>-x86_64.AppImage` (`-aarch64` on ARM) |
| [tar.gz / zip](#archives) | all three | extract and run |
| [AUR, winget](#aur-and-winget) | Arch, Windows | drafts, not submitted yet |
| [crates.io](#build-from-source-always-works) | anywhere Rust 1.95+ runs | `cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray` |
| [From source](#build-from-source-always-works) | anywhere Rust 1.95+ runs | `cargo install --locked --git …` |

## Homebrew (macOS and Linux)

```sh
brew install singhpratech/tap/gpuviewer
```

The tap installs the prebuilt release archive on Apple Silicon Macs and x86_64 Linux,
and builds from source on Intel Macs (Rust is pulled in automatically). Homebrew sets no
`com.apple.quarantine` attribute, so Gatekeeper never blocks the unsigned binaries.
`brew upgrade` picks up a new release once the tap's formula has been bumped to it. The
tap's `bump.yml` workflow does that: it is run by hand on release day and is also
scheduled daily as a backstop (GitHub may delay or skip scheduled runs, so the schedule is
not a promise of when). Publishing a release does not bump the formula by itself yet. It reads the latest GitHub release, takes each platform's checksum
from the release's own `SHA256SUMS-<target>` asset, and commits the new formula only after
`brew audit`, `brew install` and `brew test` pass on Linux; the macOS install and test (the
tap's `test.yml`) run right after that commit.

## One-line install

```sh
# Linux (x86_64, ARM64) / macOS (Apple Silicon)
curl -fsSL https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.sh | sh
```

```powershell
# Windows (x86_64, ARM64)
irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex
```

Both scripts resolve the latest release tag, download the matching archive **and** its
`SHA256SUMS-<target>`, verify the checksum, and only then install `gpuviewer`,
`gpuviewer-gui` and `gpuviewer-tray`. They fail closed on any mismatch and never edit
your shell profile.

- **install.sh** installs to `~/.local/bin` (override with `GPUVIEWER_BIN_DIR`); pin a
  version with `GPUVIEWER_VERSION`; install from a mirror or a local directory with
  `GPUVIEWER_BASE_URL` (needs `GPUVIEWER_VERSION`; `install.ps1` takes `-BaseUrl` — the
  checksum is verified either way). It prints a PATH hint if the bin dir isn't on `PATH`,
  but won't modify it for you. On Linux it also installs the three app-menu entries and
  the icons into `$XDG_DATA_HOME` (default `~/.local/share`), with `Exec=` pointing at the
  installed binaries so the menu works before `PATH` does (`GPUVIEWER_NO_DESKTOP=1` skips
  them).
- **install.ps1** installs to `%LOCALAPPDATA%\Programs\gpuviewer` (override with `-BinDir`);
  pin with `-Version`. It idempotently appends the dir to the user-scope `Path` and
  creates a per-user Start-menu shortcut **gpuviewer** for the window app (`-NoShortcut`
  to skip it).

macOS bonus: `curl` does **not** set the `com.apple.quarantine` attribute, so the
script path sidesteps the Gatekeeper friction described under
[macOS](#macos-apple-silicon). No "Open Anyway" prompt, no `xattr` dance.

## Linux (x86_64 and ARM64, glibc 2.35 or newer)

Built on Ubuntu 22.04, so the binaries need glibc ≥ 2.35 (Ubuntu 22.04+, Debian 12+,
Fedora 36+). RHEL 9 ships glibc 2.34, so [build from source](#build-from-source-always-works)
there.

- **deb**: `sudo apt install ./gpuviewer_<ver>-1_amd64.deb` (ARM64: `_arm64.deb`)
- **rpm**: `sudo dnf install ./gpuviewer-<ver>-1.x86_64.rpm` (ARM64: `.aarch64.rpm`)

Both packages install all three binaries to `/usr/bin`, three app-menu entries
(**gpuviewer**, the window app; **gpuviewer (terminal)**; **gpuviewer tray**) and the
hicolor icons.

The deb/rpm/AppImage deliberately bundle **no** NVIDIA driver pieces and declare no
NVIDIA package dependency. gpuviewer dlopens `libnvidia-ml.so.1` at runtime and degrades
gracefully when it is absent. **`nvidia-smi` is not required** (nor the CUDA toolkit):
NVML's `libnvidia-ml.so.1` ships with every NVIDIA driver, and on Windows `nvml.dll`
comes with the driver the same way. AMD and Intel need no driver package at all: they are read
via sysfs/fdinfo. The tray needs a StatusNotifierItem host. KDE, Xfce, Cinnamon and most
others have one; stock GNOME needs the "AppIndicator and KStatusNotifierItem Support"
extension.

### AppImage

One self-contained file that runs on any distro meeting the same glibc ≥ 2.35 floor (it
does **not** bundle glibc, nor the NVIDIA or graphics drivers, which come from your
system). It carries all three programs:

| You run | You get |
|---|---|
| `./gpuviewer-<ver>-x86_64.AppImage` | the window app (`gpuviewer-gui`), or the terminal UI when there is no display (`DISPLAY`/`WAYLAND_DISPLAY` unset, e.g. over SSH) |
| `… --tui [args]` | the terminal UI / CLI (`gpuviewer`) |
| `… --tray [args]` | the background recorder (`gpuviewer-tray`) |
| `… --gui` | the window app, explicitly |
| `… <any other args>` | the CLI, e.g. `… report --since 12h`, `… --json --once`, `… --version` |

```sh
chmod +x gpuviewer-<ver>-x86_64.AppImage
./gpuviewer-<ver>-x86_64.AppImage                 # needs libfuse2
./gpuviewer-<ver>-x86_64.AppImage --appimage-extract-and-run --tui   # without FUSE
```

The tray's "Start at login" works from the AppImage: its autostart entry names the
AppImage file itself plus `--tray`, so keep the file where it is (or re-toggle the
option after moving it).

### Archives

`gpuviewer-<ver>-x86_64-unknown-linux-gnu.tar.gz` (ARM64: `aarch64-unknown-linux-gnu`) holds the three binaries, the README
and licenses, plus a `share/` tree (`applications/*.desktop`,
`icons/hicolor/…/gpuviewer.png|svg`) laid out to copy straight into `~/.local/share` or
`/usr/share`:

```sh
tar xzf gpuviewer-<ver>-x86_64-unknown-linux-gnu.tar.gz
cd gpuviewer-<ver>-x86_64-unknown-linux-gnu
install -m755 gpuviewer gpuviewer-gui gpuviewer-tray ~/.local/bin/
cp -r share/. ~/.local/share/      # optional: app-menu entries + icons
```

## Windows (x86_64 and ARM64)

Use the [one-liner](#one-line-install), or unzip
`gpuviewer-<ver>-x86_64-pc-windows-msvc.zip`. It holds `gpuviewer-gui.exe` (the window
app), `gpuviewer.exe` (CLI/terminal UI) and `gpuviewer-tray.exe` (notification-area
recorder). Keep the three together in one folder: the tray runs `gpuviewer.exe` from
next to itself. The zip's `README-windows.txt` explains adding the window app to the
Start menu by hand: right-click `gpuviewer-gui.exe` → **Pin to Start**, or put a
shortcut in `%APPDATA%\Microsoft\Windows\Start Menu\Programs`.

SmartScreen flags each unsigned exe on first launch: choose **More info → Run anyway**.

## macOS (Apple Silicon)

**Easiest:** `brew install singhpratech/tap/gpuviewer`, or the curl one-liner. Neither
sets the quarantine attribute.

The `gpuviewer-<ver>-aarch64-apple-darwin.tar.gz` archive holds the three binaries and
`INSTALL-macos.txt`. They are plain binaries, not a `.app` bundle: run `gpuviewer-gui` for
the window, `gpuviewer` for the terminal UI, `gpuviewer-tray &` for the menu-bar recorder.

Browser downloads get the `com.apple.quarantine` attribute (Archive Utility propagates
it into the extracted files), and macOS Sequoia 15.1+ removed the ctrl-click
"Open anyway" bypass. Pick one:

1. Clear the quarantine attribute from all three binaries at once, inside the extracted
   folder:

   ```sh
   xattr -dr com.apple.quarantine .
   ```

2. Approve each binary under **System Settings → Privacy & Security → "Open Anyway"**
   after its first blocked launch.
3. Download with curl or wget instead of a browser. Neither sets the quarantine
   attribute:

   ```sh
   curl -LO <release asset URL>
   ```

macOS exposes device-level GPU readings only. Per-process GPU usage is not available to
applications, so the process list is empty by OS design.

## AUR and winget

Drafts live in [`packaging/`](../../packaging/README.md): an AUR `gpuviewer-bin` PKGBUILD
(installs the release tarball) and winget manifests for the Windows zip. They are not
submitted yet, because submission needs the maintainer's AUR and winget-pkgs accounts.
Until they are, use the channels above.

## Upgrading from 0.2.x: a one-way history upgrade

0.3.0 upgrades your history database (`history.db`) from schema v4 to v5 the first time
it records into it. The upgrade only adds columns, and it keeps every recorded sample and
event. It cannot be undone. A 0.2.x binary pointed at an upgraded file (an old
`cargo install` copy left on `PATH`, or a downgrade) still monitors live and can still
`report` and `export` from it, but it will not record into it. It prints "its schema is
v5, written by a newer gpuviewer than this build" and leaves the file untouched. Remove
or upgrade any older copy, or give it its own file with `--db`.

## Verify what you downloaded

```sh
sha256sum -c --ignore-missing SHA256SUMS-<target>   # shasum -a 256 -c on macOS
gh attestation verify <file> -R singhpratech/gpuviewer
```

## Build from source (always works)

Needs Rust 1.95+ (the declared MSRV); no GPU, no vendor SDK, no system SQLite. All
dependencies build from source. From crates.io, all three programs in one line:

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
```

Or straight from the repository:

```sh
cargo install --locked --git https://github.com/singhpratech/gpuviewer gpuviewer-tui
cargo install --locked --git https://github.com/singhpratech/gpuviewer gpuviewer-tray
cargo install --locked --git https://github.com/singhpratech/gpuviewer gpuviewer-gui
```

The installed binaries are `gpuviewer`, `gpuviewer-tray` and `gpuviewer-gui`. Or clone and
build all three at once: they land in `target/release/`.

```sh
cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui
```

(A bare `cargo build --release` builds only `gpuviewer`: the tray and the GUI are not
default workspace members.) Beyond Rust and a C compiler (SQLite is bundled and compiled
from source), no system packages or headers are needed to build any of the three, the GUI
included: its X11, Wayland and xkbcommon libraries are loaded at run time, not linked (CI
builds and tests it on runners that install none of their headers).
