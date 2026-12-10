//! The process-signal tests: `K` (end — the confirm offers only the signals that end a
//! process), `!` (the other signals, a separate prompt), `m` marks, and the guards both
//! go through. Split out of `app/tests.rs` (its line budget); the fixtures live there.

use super::*;

/// Cycle-1 grading: `K` on a simulated (--mock) process armed a REAL signal at the
/// invented pid. It is refused before any confirm, with the true reason.
#[test]
fn k_refuses_a_simulated_process() {
    let mut app = App::new(test_collector(None));
    set_procs(&app, 0, vec![gpu_proc(std::process::id(), "sim", 1, 5.0)]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    assert!(
        app.signal_confirm.is_none(),
        "no confirm armed for a mock row"
    );
    assert!(
        app.notice.as_deref().unwrap().contains("simulated process"),
        "{:?}",
        app.notice
    );
}

/// Checklist 1.3: `K`'s confirm offers ONLY the signals that end a process — its prompt
/// names SIGINT (unix) / SIGTERM / SIGKILL and nothing else, and every other signal's
/// key cancels it (no "more" step inside it). `!` is the separate, explicitly named
/// action for the rest, and it never answers to an ending key. A real (non-mock) row of
/// a process that is gone by the time the key lands: nothing can be signalled by
/// accident, whatever the code under test does.
#[test]
fn k_confirm_offers_only_signals_that_end_a_process() {
    use gpuviewer_core::proc_signal::Sig;
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    // An identity that cannot match any live process (start time 1 ms after epoch):
    // a key that wrongly delivered would be refused as Recycled, never sent.
    let mut p = gpu_proc(u32::MAX - 7, "trainer", 1, 5.0);
    p.start_ms = Some(1);
    set_procs(&app, 0, vec![p]);
    app.handle_key(KeyCode::Char('j'));
    // Every non-ending key (and the old "more" step's `m`) cancels K's confirm.
    for key in std::iter::once('m').chain(Sig::MORE.iter().map(|s| s.key())) {
        app.handle_key(KeyCode::Char('K'));
        let prompt = draw_sized(&app, 220, 40);
        for s in Sig::MORE {
            assert!(
                !prompt.contains(s.name()),
                "K offers {}:\n{prompt}",
                s.name()
            );
        }
        assert!(!prompt.contains("more signals"), "{prompt}");
        #[cfg(unix)]
        assert!(
            prompt.contains("end trainer")
                && prompt.contains("i SIGINT")
                && prompt.contains("y SIGTERM")
                && prompt.contains("K SIGKILL"),
            "{prompt}"
        );
        #[cfg(windows)]
        assert!(prompt.contains("TerminateProcess"), "{prompt}");
        app.handle_key(KeyCode::Char(key));
        assert!(app.signal_confirm.is_none(), "{key:?} left a prompt open");
        assert_eq!(
            app.notice.as_deref(),
            Some("cancelled — nothing sent"),
            "{key:?} after K"
        );
    }
    // `!`: the separate "send a signal" prompt (unix), which never answers to an
    // ending key; Windows has no other signals and says so.
    app.handle_key(KeyCode::Char('!'));
    #[cfg(unix)]
    {
        let prompt = draw_sized(&app, 220, 40);
        assert!(prompt.contains("signal trainer"), "{prompt}");
        for s in Sig::MORE {
            assert!(prompt.contains(s.name()), "{prompt}");
        }
        for s in Sig::ALL {
            assert!(
                !prompt.contains(s.name()),
                "! offers {}:\n{prompt}",
                s.name()
            );
        }
        for key in Sig::ALL.map(|s| s.key()) {
            app.handle_key(KeyCode::Char(key));
            assert_eq!(app.notice.as_deref(), Some("cancelled — nothing sent"));
            app.handle_key(KeyCode::Char('!'));
        }
        app.handle_key(KeyCode::Esc);
        assert!(app.signal_confirm.is_none());
    }
    #[cfg(windows)]
    {
        assert!(app.signal_confirm.is_none());
        assert!(app.notice.as_deref().unwrap().contains("no other signals"));
    }
}

/// `!` is refused for a simulated (--mock) row exactly like `K`: the pid is invented.
#[test]
fn bang_refuses_a_simulated_process() {
    let mut app = App::new(test_collector(None));
    set_procs(&app, 0, vec![gpu_proc(std::process::id(), "sim", 1, 5.0)]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('!'));
    assert!(app.signal_confirm.is_none());
    let n = app.notice.as_deref().unwrap();
    #[cfg(unix)]
    assert!(n.contains("simulated process"), "{n}");
    #[cfg(windows)]
    assert!(n.contains("no other signals"), "{n}");
}

/// SIGINT is the confirm's `i` (unix): Python's KeyboardInterrupt / checkpoint path.
#[cfg(target_os = "linux")]
#[test]
fn k_then_i_sends_sigint() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = gpuviewer_core::proc_meta::ProcIdentity::new().lookup(pid).1;
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    let mut p = gpu_proc(pid, "sleep", 1, 5.0);
    p.start_ms = start;
    set_procs(&app, 0, vec![p]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    let screen = draw_sized(&app, 160, 40);
    assert!(screen.contains("i SIGINT"), "{screen}");
    app.handle_key(KeyCode::Char('i'));
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGINT));
    assert!(app.notice.as_deref().unwrap().contains("sent SIGINT"));
}

/// `K` arms a confirm in the footer; any key but `i`/`y`/`K` cancels with nothing sent;
/// `y` sends SIGTERM to exactly the selected (own, same-identity) process.
#[cfg(target_os = "linux")]
#[test]
fn k_confirms_before_ending_the_selected_process() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = gpuviewer_core::proc_meta::ProcIdentity::new().lookup(pid).1;
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    let mut p = gpu_proc(pid, "sleep", 1, 5.0);
    p.start_ms = start;
    set_procs(&app, 0, vec![p]);
    app.handle_key(KeyCode::Char('K'));
    assert!(app.signal_confirm.is_none(), "nothing selected yet");
    assert!(app.notice.is_some());
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    assert_eq!(
        app.signal_confirm.as_ref().map(|c| c.targets[0].key.pid),
        Some(pid)
    );
    let screen = draw_sized(&app, 140, 40);
    assert!(screen.contains("y SIGTERM"), "{screen}");
    app.handle_key(KeyCode::Char('n'));
    assert!(app.signal_confirm.is_none());
    assert!(child.try_wait().unwrap().is_none(), "cancel sends nothing");
    app.handle_key(KeyCode::Char('K'));
    assert_eq!(app.handle_key(KeyCode::Char('y')), KeyOutcome::Continue);
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert!(app.notice.as_deref().unwrap().contains("sent SIGTERM"));
}

/// Cycle-2 grading (nvitop's tagging): `m` marks processes, the gutter and the title
/// show it, and one `K` + confirm signals every marked process through the per-row
/// guards. Esc clears the marks before it may quit.
#[cfg(target_os = "linux")]
#[test]
fn m_marks_processes_and_one_k_signals_them_all() {
    use std::os::unix::process::ExitStatusExt;
    let (c1, p1) = own_sleeper("one");
    let (c2, p2) = own_sleeper("two");
    let (c3, p3) = own_sleeper("three");
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    ledger_frame(&app, vec![p1, p2, p3]);
    app.handle_key(KeyCode::Char('j'));
    let first = app.procs.selected.unwrap().pid;
    app.handle_key(KeyCode::Char('m'));
    let second = app.procs.selected.unwrap().pid;
    assert_ne!(first, second, "m steps down to the next row");
    app.handle_key(KeyCode::Char('m'));
    assert_eq!(app.procs.marks.len(), 2);
    let screen = draw_sized(&app, 200, 40);
    assert!(screen.contains("2 marked"), "{screen}");
    assert_eq!(screen.matches('●').count(), 2, "{screen}");
    // m on a marked row unmarks it; marking it again restores the pair.
    let select = |app: &mut App, pid: u32| {
        app.procs.selected = app
            .proc_rows()
            .live
            .iter()
            .find(|r| r.key.pid == pid)
            .map(|r| r.key);
    };
    select(&mut app, second);
    app.handle_key(KeyCode::Char('m'));
    assert_eq!(app.procs.marks.len(), 1);
    select(&mut app, second);
    app.handle_key(KeyCode::Char('m'));
    app.handle_key(KeyCode::Char('K'));
    let screen = draw_sized(&app, 200, 40);
    assert!(screen.contains("end 2 marked processes"), "{screen}");
    app.handle_key(KeyCode::Char('y'));
    let notice = app.notice.clone().unwrap();
    assert!(
        notice.contains("SIGTERM sent to 2 of 2 marked processes"),
        "{notice}"
    );
    for mut c in [c1, c2, c3] {
        if c.id() == first || c.id() == second {
            assert_eq!(c.wait().unwrap().signal(), Some(libc::SIGTERM));
        } else {
            assert!(c.try_wait().unwrap().is_none(), "the unmarked one lives");
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    // Esc clears the marks first, then quits.
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert!(app.procs.marks.is_empty());
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
}

/// Cycle-2 grading (nvtop's F9 list), reshaped by checklist 1.3: the other signals are
/// their own action, `!` ("send a signal"), never a step inside `K`'s end confirm. Their
/// keys act ONLY in that prompt — a stray `s` after `K` cancels and never pauses a job.
/// SIGSTOP and SIGCONT go through the same guards, are narrated on the process in the
/// session ledger (the popup lists them), and never become an exit's recorded cause.
#[cfg(target_os = "linux")]
#[test]
fn more_signals_pause_and_resume_and_are_narrated() {
    let state = |pid: u32| -> char {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        stat[stat.rfind(')').unwrap() + 2..].chars().next().unwrap()
    };
    let wait_state = |pid: u32, want: char| {
        for _ in 0..200 {
            if state(pid) == want {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("pid {pid} is {} not {want}", state(pid));
    };
    let (mut child, p) = own_sleeper("trainer");
    let pid = child.id();
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    ledger_frame(&app, vec![p]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    let screen = draw_sized(&app, 200, 40);
    assert!(!screen.contains("more signals"), "{screen}");
    // After `K`, `s` cancels.
    app.handle_key(KeyCode::Char('s'));
    assert!(app.notice.as_deref().unwrap().contains("cancelled"));
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_ne!(state(pid), 'T', "a stray s paused nothing");
    app.handle_key(KeyCode::Char('!'));
    let screen = draw_sized(&app, 220, 40);
    assert!(screen.contains("signal trainer"), "{screen}");
    assert!(screen.contains("s SIGSTOP"), "{screen}");
    assert!(screen.contains("c SIGCONT"), "{screen}");
    app.handle_key(KeyCode::Char('s'));
    assert!(app.notice.as_deref().unwrap().contains("sent SIGSTOP"));
    wait_state(pid, 'T');
    app.handle_key(KeyCode::Char('!'));
    app.handle_key(KeyCode::Char('c'));
    wait_state(pid, 'S');
    {
        let sh = app.collector.shared.lock().unwrap();
        let names: Vec<&str> = sh
            .ledger
            .live(&0, pid)
            .unwrap()
            .signals
            .iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["SIGSTOP", "SIGCONT"]);
    }
    app.handle_key(KeyCode::Char(' '));
    let screen = draw_sized(&app, 200, 50);
    assert!(screen.contains("SIGSTOP"), "{screen}");
    assert!(screen.contains("(sent from here)"), "{screen}");
    // Never a recorded exit cause.
    let notes = gpuviewer_ipc::signals::read(&gpuviewer_ipc::state_dir(), gpuviewer_core::now_ms());
    assert!(
        !notes.iter().any(|n| n.pid == pid),
        "STOP/CONT left an exit note: {notes:?}"
    );
    let _ = child.kill();
    let _ = child.wait();
}
