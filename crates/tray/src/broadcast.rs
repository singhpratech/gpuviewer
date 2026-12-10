//! One collector, many viewers: the tray's child is the only process polling the GPUs,
//! and this hub re-broadcasts its NDJSON v1 lines — byte for byte, never re-encoded —
//! to local subscribers (the desktop GUI) connected over [`crate::endpoint`].
//!
//! Each subscriber gets its own writer thread fed by a BOUNDED queue. Publishing is a
//! non-blocking `try_send` under a short lock, so the tray's stdout reader — and with
//! it the recorder child, which would block on a full pipe — never waits on a viewer:
//!
//! - a subscriber whose queue is full is dropped on the spot (it can reconnect, and
//!   the newest frame is the first thing a reconnect receives);
//! - a write that cannot complete within [`WRITE_TIMEOUT`] ends that subscriber too, so
//!   a stalled reader never pins a thread and a socket forever.
//!
//! On connect a subscriber receives, in order: the `hello` handshake line (who serves
//! this stream — see [`hello_line`]), then the latest frame (so a viewer paints at once
//! instead of waiting up to a backed-off 10 s tick), then every line after.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Lines queued per subscriber before it counts as slow and is dropped. A minute of
/// 1 Hz frames plus their events; bounded so one stuck viewer costs at most this many
/// frames of memory.
pub const QUEUE_LINES: usize = 64;
/// Bytes queued per subscriber (line bytes not yet written to it) before it counts as
/// slow and is dropped. [`QUEUE_LINES`] alone bounds memory only while lines are small:
/// at the documented scale (16 GPUs × 5,000 processes) a frame is tens of MB, and 64 of
/// them queued behind one stuck viewer would pin gigabytes. Two maximal lines (the line
/// cap is sized from the LARGEST documented-scale frame, ~199 MB, so this is 512 MiB):
/// the connect-time hello + latest frame always fit, a viewer writing one max-size frame
/// can have the next queued, and one further behind is dropped (it reconnects onto the
/// newest frame). Queued lines are `Arc`-shared, so stuck viewers pin one backlog of
/// frames between them, not a copy each; at a typical 42 MB frame the 64-line
/// [`QUEUE_LINES`] bound and this one drop a viewer about a dozen frames behind.
pub const QUEUE_BYTES: usize = 2 * crate::supervisor::MAX_LINE_BYTES;
/// A single write blocked this long ends the subscriber (its socket buffer is full and
/// it is not reading).
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// More concurrent viewers than this are refused at connect (each costs a thread).
pub const MAX_SUBSCRIBERS: usize = 16;

/// Where a subscriber's lines go: a connected local socket / named pipe in production,
/// an in-memory or socketpair sink in tests.
pub trait Sink: Send + 'static {
    /// Write all of `buf`, failing after the sink's own write timeout instead of
    /// blocking forever.
    fn write_bounded(&mut self, buf: &[u8]) -> io::Result<()>;
}

type Line = Arc<[u8]>;

struct Sub {
    tx: SyncSender<Line>,
    /// Bytes handed to this subscriber's queue and not yet written out.
    pending: Arc<AtomicUsize>,
    /// Set when the hub drops this subscriber, so its writer stops after the write in
    /// progress instead of draining a backlog the viewer will never read in time.
    dropped: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    latest_frame: Option<Line>,
    subs: Vec<Sub>,
    closed: bool,
    /// Subscribers dropped for being slow (diagnostics and tests).
    dropped_slow: u64,
}

pub struct Hub {
    hello: Line,
    queue: usize,
    queue_bytes: usize,
    write_timeout: Duration,
    state: Mutex<State>,
}

/// What a line from the child is, as far as forwarding cares (defined beside the fold
/// that classifies it, in `gpuviewer_ipc::status`).
pub use gpuviewer_ipc::status::Kind;

/// The handshake each subscriber reads first. Additive under the v1 rules: a new
/// `"type"` that generic consumers must ignore. `db` is the explicit `--db` the
/// recorder was given, `null` for gpuviewer's per-OS default of that flavor;
/// `interval_ms` likewise `null` for gpuviewer's default.
pub fn hello_line(
    pid: u32,
    mock: bool,
    db: Option<&std::path::Path>,
    interval_ms: Option<u64>,
) -> Vec<u8> {
    // The shared contract type: the window parses with the same struct.
    gpuviewer_ipc::Hello::new(pid, mock, db, interval_ms).line()
}

impl Hub {
    pub fn new(hello: Vec<u8>) -> Arc<Self> {
        Self::with_limits(hello, QUEUE_LINES, WRITE_TIMEOUT)
    }

    pub fn with_limits(hello: Vec<u8>, queue: usize, write_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            hello: hello.into(),
            // Room for the hello and the latest frame on connect.
            queue: queue.max(2),
            queue_bytes: QUEUE_BYTES,
            write_timeout,
            state: Mutex::new(State::default()),
        })
    }

    /// The same hub with a per-subscriber byte budget other than [`QUEUE_BYTES`] (tests).
    #[cfg(test)]
    pub fn with_byte_budget(hello: Vec<u8>, queue_bytes: usize) -> Arc<Self> {
        let mut hub = Self::with_limits(hello, QUEUE_LINES, WRITE_TIMEOUT);
        Arc::get_mut(&mut hub).expect("fresh").queue_bytes = queue_bytes;
        hub
    }

    pub fn write_timeout(&self) -> Duration {
        self.write_timeout
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forward one line of the child's stdout. Never blocks beyond the hub's own lock.
    pub fn publish(&self, raw: &[u8], kind: Kind) {
        if kind == Kind::NotV1 {
            return;
        }
        let mut st = self.state();
        if st.closed || (st.subs.is_empty() && kind != Kind::Frame) {
            return;
        }
        let mut owned = Vec::with_capacity(raw.len() + 1);
        owned.extend_from_slice(raw);
        if owned.last() != Some(&b'\n') {
            owned.push(b'\n');
        }
        let line: Line = owned.into();
        if kind == Kind::Frame {
            st.latest_frame = Some(Arc::clone(&line));
        }
        let mut slow = 0;
        let budget = self.queue_bytes;
        let len = line.len();
        st.subs.retain(|s| {
            // Over its byte budget = as slow as a full line queue.
            if s.pending.load(Ordering::SeqCst).saturating_add(len) > budget {
                s.dropped.store(true, Ordering::SeqCst);
                slow += 1;
                return false;
            }
            s.pending.fetch_add(len, Ordering::SeqCst);
            match s.tx.try_send(Arc::clone(&line)) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    s.dropped.store(true, Ordering::SeqCst);
                    slow += 1;
                    false
                }
                // Its writer already ended (the viewer hung up, or a write timed out).
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        st.dropped_slow += slow;
    }

    /// Add a subscriber. `false` = refused (hub closed, or [`MAX_SUBSCRIBERS`] reached);
    /// the sink is dropped, which closes the connection.
    pub fn subscribe(self: &Arc<Self>, mut sink: impl Sink) -> bool {
        let mut st = self.state();
        st.subs.retain(|s| !s.dropped.load(Ordering::SeqCst));
        if st.closed || st.subs.len() >= MAX_SUBSCRIBERS {
            return false;
        }
        let (tx, rx) = mpsc::sync_channel::<Line>(self.queue);
        // Under the lock, before the subscriber is visible to `publish`: the hello and
        // the latest frame are first, and no line can overtake them.
        let pending = Arc::new(AtomicUsize::new(0));
        if tx.try_send(Arc::clone(&self.hello)).is_ok() {
            pending.fetch_add(self.hello.len(), Ordering::SeqCst);
        }
        if let Some(f) = &st.latest_frame {
            if tx.try_send(Arc::clone(f)).is_ok() {
                pending.fetch_add(f.len(), Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        let written = Arc::clone(&pending);
        let spawned = std::thread::Builder::new()
            .name("tray-subscriber".into())
            .spawn(move || {
                while let Ok(line) = rx.recv() {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    if sink.write_bounded(&line).is_err() {
                        flag.store(true, Ordering::SeqCst);
                        break;
                    }
                    written.fetch_sub(line.len(), Ordering::SeqCst);
                }
                // `sink` drops here: the viewer sees EOF and may reconnect.
            });
        if spawned.is_err() {
            return false;
        }
        st.subs.push(Sub {
            tx,
            pending,
            dropped,
        });
        true
    }

    /// Live subscribers (ones already known to have ended are not counted).
    #[cfg(test)]
    pub fn subscribers(&self) -> usize {
        let st = self.state();
        st.subs
            .iter()
            .filter(|s| !s.dropped.load(Ordering::SeqCst))
            .count()
    }

    #[cfg(test)]
    pub fn dropped_slow(&self) -> u64 {
        self.state().dropped_slow
    }

    /// Stop serving: every subscriber's queue is closed (its writer ends after the
    /// lines already queued — the child's stop mark included) and new ones are refused.
    pub fn close(&self) {
        let mut st = self.state();
        st.closed = true;
        st.subs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;
    use std::time::Instant;

    /// A sink that hands every write to the test.
    struct ChanSink(mpsc::Sender<Vec<u8>>);
    impl Sink for ChanSink {
        fn write_bounded(&mut self, buf: &[u8]) -> io::Result<()> {
            self.0
                .send(buf.to_vec())
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    /// A sink that never completes a write until released — a viewer that stopped
    /// reading. Fails once the hub's timeout would have expired.
    struct StuckSink(Arc<AtomicBool>);
    impl Sink for StuckSink {
        fn write_bounded(&mut self, _: &[u8]) -> io::Result<()> {
            while !self.0.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(io::ErrorKind::TimedOut.into())
        }
    }

    fn sub(hub: &Arc<Hub>) -> Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        assert!(hub.subscribe(ChanSink(tx)));
        rx
    }

    fn next(rx: &Receiver<Vec<u8>>) -> String {
        String::from_utf8(rx.recv_timeout(Duration::from_secs(5)).expect("a line")).unwrap()
    }

    const HELLO: &[u8] = b"{\"v\":1,\"type\":\"hello\"}\n";

    #[test]
    fn zero_subscribers_costs_nothing_but_keeps_the_latest_frame() {
        let hub = Hub::new(HELLO.to_vec());
        hub.publish(b"{\"v\":1,\"type\":\"event\"}", Kind::Other);
        hub.publish(b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":1}", Kind::Frame);
        hub.publish(b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}\n", Kind::Frame);
        assert_eq!(hub.subscribers(), 0);
        // The first subscriber still paints immediately: hello, then the NEWEST frame.
        let rx = sub(&hub);
        assert_eq!(next(&rx), String::from_utf8_lossy(HELLO));
        assert_eq!(next(&rx), "{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}\n");
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "no backlog replay"
        );
    }

    #[test]
    fn one_and_three_subscribers_see_every_line_unchanged_and_in_order() {
        for n in [1usize, 3] {
            let hub = Hub::new(HELLO.to_vec());
            let rxs: Vec<_> = (0..n).map(|_| sub(&hub)).collect();
            assert_eq!(hub.subscribers(), n);
            // Bytes, unchanged — including non-ASCII and the absence of a newline.
            let lines: [&[u8]; 3] = [
                b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":1,\"name\":\"\xc3\xa9\"}\n",
                b"{\"v\":1,\"type\":\"event\",\"kind\":\"idle_gap\"}",
                b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}\n",
            ];
            hub.publish(lines[0], Kind::Frame);
            hub.publish(b"not json at all", Kind::NotV1);
            hub.publish(lines[1], Kind::Other);
            hub.publish(lines[2], Kind::Frame);
            for rx in &rxs {
                assert_eq!(next(rx), String::from_utf8_lossy(HELLO));
                assert_eq!(
                    next(rx),
                    "{\"v\":1,\"type\":\"frame\",\"ts_ms\":1,\"name\":\"é\"}\n"
                );
                assert_eq!(
                    next(rx),
                    "{\"v\":1,\"type\":\"event\",\"kind\":\"idle_gap\"}\n"
                );
                assert_eq!(next(rx), "{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}\n");
                assert!(
                    rx.recv_timeout(Duration::from_millis(50)).is_err(),
                    "junk is never forwarded"
                );
            }
        }
    }

    /// Cycle 3: with frames of tens of MB (the documented scale), 64 queued lines behind
    /// one stuck viewer would pin gigabytes. A subscriber past its BYTE budget is dropped
    /// like one past its line count; a healthy one beside it keeps every line.
    #[test]
    fn a_subscriber_over_its_byte_budget_is_dropped() {
        let hub = Hub::with_byte_budget(HELLO.to_vec(), 10_000);
        let release = Arc::new(AtomicBool::new(false));
        assert!(hub.subscribe(StuckSink(Arc::clone(&release))));
        let healthy = sub(&hub);
        let big = format!(
            "{{\"v\":1,\"type\":\"frame\",\"pad\":\"{}\"}}",
            "x".repeat(3_000)
        );
        // The healthy viewer drains as it goes (its writer thread has finished each
        // write before the next publish), so it never nears the budget.
        let drained = |rx: &Receiver<Vec<u8>>| {
            assert_eq!(next(rx), format!("{big}\n"));
            std::thread::sleep(Duration::from_millis(30));
        };
        assert_eq!(next(&healthy), String::from_utf8_lossy(HELLO));
        for _ in 0..3 {
            hub.publish(big.as_bytes(), Kind::Frame);
            drained(&healthy);
        }
        assert_eq!(hub.subscribers(), 2, "three 3 KB lines fit 10 KB");
        hub.publish(big.as_bytes(), Kind::Frame);
        assert_eq!(hub.subscribers(), 1, "the fourth is over budget: dropped");
        assert_eq!(hub.dropped_slow(), 1);
        drained(&healthy);
        for _ in 0..10 {
            hub.publish(big.as_bytes(), Kind::Frame);
            drained(&healthy);
        }
        assert_eq!(hub.subscribers(), 1);
        release.store(true, Ordering::SeqCst);
    }

    /// A viewer that stops reading is dropped once its queue fills — and publishing
    /// never waits on it, so the tray's reader (and the recorder behind its pipe) never
    /// stalls. The healthy subscriber beside it is unaffected.
    #[test]
    fn a_slow_subscriber_is_dropped_without_blocking_the_publisher() {
        let hub = Hub::with_limits(HELLO.to_vec(), 16, Duration::from_millis(200));
        let release = Arc::new(AtomicBool::new(false));
        assert!(hub.subscribe(StuckSink(Arc::clone(&release))));
        let healthy = sub(&hub);
        let mut slowest = Duration::ZERO;
        for i in 0..100 {
            let line = format!("{{\"v\":1,\"type\":\"frame\",\"ts_ms\":{i}}}");
            let t = Instant::now();
            hub.publish(line.as_bytes(), Kind::Frame);
            slowest = slowest.max(t.elapsed());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            slowest < Duration::from_millis(50),
            "publish blocked: {slowest:?}"
        );
        assert_eq!(hub.subscribers(), 1, "the stuck one is gone");
        assert_eq!(hub.dropped_slow(), 1);
        assert_eq!(next(&healthy), String::from_utf8_lossy(HELLO));
        for i in 0..100 {
            assert_eq!(
                next(&healthy),
                format!("{{\"v\":1,\"type\":\"frame\",\"ts_ms\":{i}}}\n")
            );
        }
        release.store(true, Ordering::SeqCst);
    }

    /// Dropped (or hung up), a viewer can come back: the reconnect starts with the
    /// hello and the newest frame again.
    #[test]
    fn a_dropped_viewer_can_reconnect_and_repaints_from_the_latest_frame() {
        let hub = Hub::with_limits(HELLO.to_vec(), 2, Duration::from_millis(200));
        let rx = sub(&hub);
        drop(rx); // the viewer went away
        hub.publish(b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":7}", Kind::Frame);
        hub.publish(b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":8}", Kind::Frame);
        // The writer thread notices the hang-up on its own schedule: under load it can
        // have dequeued the hello without yet failing the write, so both frames still
        // fit. Wait for it (bounded) instead of asserting a scheduling order.
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.subscribers() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(hub.subscribers(), 0);
        let rx = sub(&hub);
        assert_eq!(next(&rx), String::from_utf8_lossy(HELLO));
        assert_eq!(next(&rx), "{\"v\":1,\"type\":\"frame\",\"ts_ms\":8}\n");
    }

    #[test]
    fn closing_refuses_new_subscribers_and_caps_hold() {
        let hub = Hub::new(HELLO.to_vec());
        let keep: Vec<_> = (0..MAX_SUBSCRIBERS).map(|_| sub(&hub)).collect();
        let (tx, _rx) = mpsc::channel();
        assert!(!hub.subscribe(ChanSink(tx)), "over the cap");
        hub.close();
        let (tx, _rx) = mpsc::channel();
        assert!(!hub.subscribe(ChanSink(tx)), "closed");
        // Queued lines still reach existing subscribers; then their streams end.
        for rx in &keep {
            assert_eq!(next(rx), String::from_utf8_lossy(HELLO));
            assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
        }
    }

    #[test]
    fn hello_names_the_source_and_flavor() {
        let h = hello_line(42, true, Some(std::path::Path::new("/d/h.db")), None);
        assert_eq!(h.last(), Some(&b'\n'));
        let v: serde_json::Value = serde_json::from_slice(&h).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["type"], "hello");
        assert_eq!(v["source"], "gpuviewer-tray");
        assert_eq!(v["pid"], 42);
        assert_eq!(v["mock"], true);
        assert_eq!(v["db"], "/d/h.db");
        assert!(v["interval_ms"].is_null());
        let h = hello_line(1, false, None, Some(500));
        let v: serde_json::Value = serde_json::from_slice(&h).unwrap();
        assert!(v["db"].is_null());
        assert_eq!(v["interval_ms"], 500);
    }
}
