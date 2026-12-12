//! Terminal plumbing the run loop needs: mouse capture and the UI-thread panic hook that
//! restores the terminal before the message prints.

/// Turn terminal mouse reporting on or off. Best-effort: a terminal that cannot do it
/// simply keeps working keyboard-only.
pub(super) fn set_mouse_capture(on: bool) {
    use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
    use ratatui::crossterm::execute;
    let mut out = std::io::stdout();
    let _ = if on {
        execute!(out, EnableMouseCapture)
    } else {
        execute!(out, DisableMouseCapture)
    };
}

pub(super) type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;
pub(super) type SharedHook = std::sync::Arc<PanicHook>;

thread_local! {
    /// Set on the thread that owns the terminal (the one running [`App::run`]).
    static UI_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark the calling thread as the UI thread: only a panic HERE takes the terminal down.
pub(super) fn mark_ui_thread() {
    UI_THREAD.with(|c| c.set(true));
}

pub(super) fn on_ui_thread() -> bool {
    UI_THREAD.with(std::cell::Cell::get)
}

/// The process-global panic hook for a TUI session. Panics are process-wide, but only a
/// panic on the UI thread ends the UI; the collector thread's tick panics are caught by
/// its firewall (`Engine::tick_guarded`, `catch_unwind`) and collection — and the UI —
/// carry on. Restoring the terminal (leaving raw mode and the alternate screen, turning
/// mouse capture off) for THOSE left the still-running TUI drawing into a cooked,
/// scrolled terminal. So: a UI-thread panic runs `restoring` (ratatui's hook: restore,
/// then print) after releasing the mouse; any other thread's panic runs only `base` (the
/// pre-TUI hook, which prints the message — never swallowed) and never touches the
/// terminal. A collector that gives up for good says so through `Shared::stopped` (the
/// STOPPED banner and STALE tags), which needs the terminal intact to be seen.
pub(super) fn install_ui_panic_hook(base: SharedHook, restoring: PanicHook, mouse: bool) {
    std::panic::set_hook(Box::new(move |info| {
        if !on_ui_thread() {
            base(info);
            return;
        }
        if mouse {
            set_mouse_capture(false);
        }
        restoring(info);
    }));
}
