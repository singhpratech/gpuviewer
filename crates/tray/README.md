# gpuviewer-tray

**Keep gpuviewer recording after you close the window.**

`gpuviewer-tray` puts the [gpuviewer](https://github.com/singhpratech/gpuviewer) recorder in
your system tray. It supervises `gpuviewer --json` as a child, so it uses the same
recorder, database lock and clean shutdown as the terminal UI. Closing a gpuviewer window
no longer stops the recording; only the tray menu's **Quit** does, and it writes the
recording's tail and stop mark.

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
gpuviewer-tray                 # start recording in the background
gpuviewer-tray --autostart on  # and from every login
```

- The icon color shows the GPUs' state: idle, busy, throttling, lost or unknown.
- The tooltip lists utilization, VRAM and temperature per GPU. An unreadable value shows
  "—", never 0.
- Left-click opens `gpuviewer-gui` if it is installed, otherwise the terminal UI.
- The menu has Pause/Resume recording and "Start at login" (a Linux autostart entry, a
  macOS LaunchAgent, or the Windows HKCU Run key).
- A crashing child is restarted with a backoff; a second tray instance is refused.

On Linux the tray needs a StatusNotifierItem host: KDE, Cinnamon, or GNOME with the
AppIndicator extension. It is pure Rust there (ksni over D-Bus), with no GTK. Windows and
macOS use `tray-icon` + `tao`; those builds compile and pass their tests in CI but have not
been run on a real desktop yet.

Licensed under MIT or Apache-2.0, at your option.
