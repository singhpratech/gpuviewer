gpuviewer for Windows (x86_64) — what is in this zip, and how to put it in the Start menu

WHAT YOU GET

  gpuviewer-gui.exe   the window app — start here
  gpuviewer.exe       the command line + terminal UI (live view, rewind, report, export,
                      view); run it from Windows Terminal / PowerShell
  gpuviewer-tray.exe  the notification-area recorder: keeps recording after you close
                      everything else ("Start at login" lives in its menu)

Keep the three .exe files TOGETHER in one folder: the tray runs gpuviewer.exe from
next to itself (before falling back to Path). All three use the same history database
(%LOCALAPPDATA%\gpuviewer\history.db), with exactly one recorder at a time.

EASIEST: THE ONE-LINE INSTALLER

    irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex

It verifies the SHA256 checksum, installs all three into
%LOCALAPPDATA%\Programs\gpuviewer, adds that folder to your user Path, and creates a
"gpuviewer" Start-menu shortcut for the window app. No admin rights needed.

BY HAND: START MENU SHORTCUT

1. Move this folder somewhere permanent, e.g. %LOCALAPPDATA%\Programs\gpuviewer
   (paste that into the File Explorer address bar).
2. Right-click gpuviewer-gui.exe -> "Pin to Start" (on Windows 11 it may be under
   "Show more options").
   Or create a shortcut to it inside
       %APPDATA%\Microsoft\Windows\Start Menu\Programs
   so it appears in the app list and in Start-menu search as "gpuviewer".
3. Optional, for the terminal UI everywhere: add the folder to your user Path
   (Settings -> System -> About -> Advanced system settings -> Environment Variables).

FIRST LAUNCH: NOT CODE-SIGNED

The executables are not code-signed. SmartScreen flags each one the first time it is
double-clicked: choose "More info" -> "Run anyway". Verify the download instead with
the SHA256SUMS-x86_64-pc-windows-msvc file from the release page (Get-FileHash), or
with GitHub build provenance:

    gh attestation verify <file> -R singhpratech/gpuviewer

Full install notes: docs/packaging/installing.md in the repository.
