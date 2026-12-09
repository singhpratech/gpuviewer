//! The per-user local endpoint viewers subscribe to (see [`crate::broadcast`]). Never
//! TCP, never the network:
//!
//! - **Linux/macOS**: a Unix domain socket, `live.sock` (`live-mock.sock` for a `--mock`
//!   tray), in `$XDG_RUNTIME_DIR/gpuviewer/` (Linux, when set) else
//!   `<temp dir>/gpuviewer-<uid>/` — session state, kept beside the tray's instance lock
//!   and out of the history-db resolver (this crate has no path dependency on it; see
//!   `instance.rs`). The directory is created 0700 and must be owned by us (a
//!   pre-created one owned by anyone else is refused, never used); the socket is chmod
//!   0600; every accepted peer's uid is checked (`SO_PEERCRED` / `getpeereid`). A
//!   leftover socket file from a crashed tray is removed only after a connect to it is
//!   refused — a live one, or anything that is not a socket, is never touched.
//! - **Windows**: a named pipe, `\\.\pipe\gpuviewer-live-<user SID>[-mock]`, created
//!   with an explicit security descriptor — owner and only ACE = the current user's SID
//!   (the DEFAULT named-pipe DACL also grants Everyone read, which would let any local
//!   user read process names) — plus `FILE_FLAG_FIRST_PIPE_INSTANCE` (a squatter that
//!   created the name first makes us refuse to serve, never join its pipe) and
//!   `PIPE_REJECT_REMOTE_CLIENTS`.
//!
//! The viewer side (`crates/gui/src/livesource.rs`) mirrors the naming and verifies
//! ownership again from its end.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::broadcast::Hub;

/// The socket's file name within its directory (Unix).
#[cfg_attr(not(unix), allow(dead_code))]
pub fn socket_name(mock: bool) -> &'static str {
    if mock {
        "live-mock.sock"
    } else {
        "live.sock"
    }
}

/// The directory holding the socket: `$XDG_RUNTIME_DIR/gpuviewer` when the runtime dir
/// is set and non-empty, else `<temp>/gpuviewer-<uid>` (the uid keeps users apart on a
/// shared `/tmp`; ownership is verified, so a squatter's directory is refused).
#[cfg_attr(not(unix), allow(dead_code))]
pub fn socket_dir(runtime_dir: Option<std::ffi::OsString>, temp_dir: &Path, uid: u32) -> PathBuf {
    match runtime_dir.filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d).join("gpuviewer"),
        None => temp_dir.join(format!("gpuviewer-{uid}")),
    }
}

/// Windows: the pipe name for a user SID string (`S-1-5-21-…`).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pipe_name(sid: &str, mock: bool) -> String {
    let mode = if mock { "-mock" } else { "" };
    format!(r"\\.\pipe\gpuviewer-live-{sid}{mode}")
}

/// A running endpoint. Dropping it (or [`Server::stop`]) stops accepting, closes the
/// hub, and removes the socket file.
pub struct Server {
    inner: Option<imp::Server>,
    hub: Arc<Hub>,
}

impl Server {
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if let Some(i) = self.inner.take() {
            i.stop();
        }
        self.hub.close();
    }
}

/// Wake a blocked accept loop (it checks its stop flag after every accept) until it
/// ends, then join it. Bounded: a wake-up that cannot get through (the endpoint was
/// removed underneath us, every pipe instance momentarily busy) must never hang quit —
/// after [`STOP_WAIT`] the thread is left to die with the process.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
fn wake_and_join(accept: std::thread::JoinHandle<()>, wake: impl Fn()) {
    let deadline = std::time::Instant::now() + STOP_WAIT;
    while !accept.is_finished() && std::time::Instant::now() < deadline {
        wake();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if accept.is_finished() {
        let _ = accept.join();
    }
}

#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

impl Drop for Server {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Start serving `hub` at the default per-user endpoint for this flavor.
pub fn serve_default(hub: &Arc<Hub>, mock: bool) -> std::io::Result<Server> {
    let inner = imp::serve_default(hub, mock)?;
    Ok(Server {
        inner: Some(inner),
        hub: Arc::clone(hub),
    })
}

/// Serve at an explicit socket path (tests).
#[cfg(all(test, unix))]
pub fn serve_at(hub: &Arc<Hub>, path: &Path) -> std::io::Result<Server> {
    Ok(Server {
        inner: Some(imp::serve_at(hub, path)?),
        hub: Arc::clone(hub),
    })
}

#[cfg(unix)]
mod imp {
    use super::*;
    use crate::broadcast::Sink;
    use std::io::{self, Write as _};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    pub fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    /// The uid of the process on the other end of a connected Unix socket.
    pub fn peer_uid(s: &UnixStream) -> io::Result<u32> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: getsockopt writes at most `len` bytes into `cred`, a plain C struct.
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let r = unsafe {
                libc::getsockopt(
                    s.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast(),
                    &mut len,
                )
            };
            if r != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(cred.uid)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let (mut uid, mut gid) = (0, 0);
            // SAFETY: plain FFI; both out-pointers are valid for the call.
            if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(uid)
        }
    }

    pub fn default_path(mock: bool) -> PathBuf {
        #[cfg(target_os = "linux")]
        let runtime = std::env::var_os("XDG_RUNTIME_DIR");
        #[cfg(not(target_os = "linux"))]
        let runtime = None;
        socket_dir(runtime, &std::env::temp_dir(), euid()).join(socket_name(mock))
    }

    /// Create the socket directory 0700, or accept an existing one only if it is a real
    /// directory (not a symlink) owned by us; group/other bits on our own directory are
    /// stripped.
    pub fn prepare_dir(dir: &Path) -> io::Result<()> {
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let md = std::fs::symlink_metadata(dir)?;
        if !md.is_dir() {
            return Err(io::Error::other(format!(
                "{} exists and is not a directory",
                dir.display()
            )));
        }
        if md.uid() != euid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} is owned by uid {}, not us — refusing to serve there",
                    dir.display(),
                    md.uid()
                ),
            ));
        }
        if md.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// A socket file already at `path`: removed only when it is a socket we own that
    /// nobody is listening on (a crashed tray's leftover).
    pub fn clear_stale(path: &Path) -> io::Result<()> {
        let md = match std::fs::symlink_metadata(path) {
            Ok(md) => md,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if !md.file_type().is_socket() || md.uid() != euid() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} exists and is not our socket — leaving it alone",
                    path.display()
                ),
            ));
        }
        match UnixStream::connect(path) {
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{} is already being served", path.display()),
            )),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(path),
            Err(e) => Err(e),
        }
    }

    struct Conn(UnixStream);
    impl Sink for Conn {
        fn write_bounded(&mut self, buf: &[u8]) -> io::Result<()> {
            // SO_SNDTIMEO (set at accept) bounds each blocking write.
            self.0.write_all(buf)
        }
    }

    pub struct Server {
        path: PathBuf,
        stop: Arc<AtomicBool>,
        accept: Option<JoinHandle<()>>,
    }

    impl Server {
        pub fn stop(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.accept.take() {
                // Wake the blocking accept with a connection of our own.
                wake_and_join(h, || drop(UnixStream::connect(&self.path)));
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub fn serve_default(hub: &Arc<Hub>, mock: bool) -> io::Result<Server> {
        serve_at(hub, &default_path(mock))
    }

    pub fn serve_at(hub: &Arc<Hub>, path: &Path) -> io::Result<Server> {
        if let Some(dir) = path.parent() {
            prepare_dir(dir)?;
        }
        clear_stale(path)?;
        let listener = UnixListener::bind(path)?;
        // The 0700 directory already keeps other users out; 0600 says so on the file.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let stop = Arc::new(AtomicBool::new(false));
        let (hub, flag) = (Arc::clone(hub), Arc::clone(&stop));
        let me = euid();
        let accept = std::thread::Builder::new()
            .name("tray-endpoint".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else {
                        // EMFILE and friends: back off instead of spinning.
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        continue;
                    };
                    match peer_uid(&conn) {
                        Ok(uid) if uid == me => {}
                        Ok(uid) => {
                            log!("gpuviewer-tray: refused a live-stream client of uid {uid}");
                            continue;
                        }
                        Err(_) => continue,
                    }
                    if conn.set_write_timeout(Some(hub.write_timeout())).is_err() {
                        continue;
                    }
                    let _ = conn.shutdown(std::net::Shutdown::Read);
                    hub.subscribe(Conn(conn));
                }
            })?;
        Ok(Server {
            path: path.to_path_buf(),
            stop,
            accept: Some(accept),
        })
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::broadcast::Sink;
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_OUTBOUND,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcessToken, WaitForSingleObject,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// An owned kernel handle.
    struct Owned(HANDLE);
    // SAFETY: a kernel handle may be used from any thread.
    unsafe impl Send for Owned {}
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: we own this handle and close it exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The current user's SID as a string (`S-1-5-21-…`).
    pub fn user_sid_string() -> io::Result<String> {
        // SAFETY: every out-pointer is valid for its call; the token handle is closed by
        // `Owned`; the buffer is sized by the first GetTokenInformation call and kept
        // alive (and u64-aligned) while the SID inside it is read.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = Owned(token);
            let mut len = 0u32;
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len);
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            if GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut n = 0;
            while *s.add(n) != 0 {
                n += 1;
            }
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
            LocalFree(s.cast());
            Ok(out)
        }
    }

    /// Owner = the user, DACL = protected, one ACE granting the user full access.
    struct Descriptor(PSECURITY_DESCRIPTOR);
    impl Descriptor {
        fn for_user(sid: &str) -> io::Result<Self> {
            let sddl = wide(&format!("O:{sid}D:P(A;;GA;;;{sid})"));
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: valid NUL-terminated input; `sd` receives a LocalAlloc'd block.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(sd))
        }
    }
    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.0) };
        }
    }
    // SAFETY: an immutable, heap-allocated descriptor read by CreateNamedPipeW only.
    unsafe impl Send for Descriptor {}

    fn create_instance(name: &[u16], sd: &Descriptor, first: bool) -> io::Result<Owned> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let mut open = PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED;
        if first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: valid name and attributes for the duration of the call.
        let h = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                open,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                0,
                0,
                &sa,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Owned(h))
    }

    fn event() -> io::Result<Owned> {
        // SAFETY: an unnamed manual-reset event, default security.
        let e = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if e.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Owned(e))
    }

    /// Block until a client connects to `pipe`.
    fn wait_connect(pipe: &Owned) -> io::Result<()> {
        let ev = event()?;
        // SAFETY: OVERLAPPED is plain data; it and `ev` outlive the wait below.
        unsafe {
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = ev.0;
            if ConnectNamedPipe(pipe.0, &mut ov) != 0 {
                return Ok(());
            }
            match GetLastError() {
                ERROR_PIPE_CONNECTED => Ok(()),
                ERROR_IO_PENDING => {
                    let mut n = 0u32;
                    if GetOverlappedResult(pipe.0, &ov, &mut n, 1) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    /// One connected client: overlapped writes, each bounded by the hub's timeout.
    struct Conn {
        pipe: Owned,
        ev: Owned,
        timeout_ms: u32,
    }
    impl Sink for Conn {
        fn write_bounded(&mut self, mut buf: &[u8]) -> io::Result<()> {
            while !buf.is_empty() {
                let chunk = buf.len().min(u32::MAX as usize) as u32;
                // SAFETY: `buf` and `ov` stay alive until the write has completed or been
                // cancelled and reaped by the blocking GetOverlappedResult below.
                let written = unsafe {
                    let mut ov: OVERLAPPED = std::mem::zeroed();
                    ov.hEvent = self.ev.0;
                    if WriteFile(
                        self.pipe.0,
                        buf.as_ptr(),
                        chunk,
                        std::ptr::null_mut(),
                        &mut ov,
                    ) == 0
                        && GetLastError() != ERROR_IO_PENDING
                    {
                        return Err(io::Error::last_os_error());
                    }
                    if WaitForSingleObject(self.ev.0, self.timeout_ms) != WAIT_OBJECT_0 {
                        CancelIoEx(self.pipe.0, &ov);
                        let mut n = 0u32;
                        GetOverlappedResult(self.pipe.0, &ov, &mut n, 1);
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    let mut n = 0u32;
                    if GetOverlappedResult(self.pipe.0, &ov, &mut n, 0) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    n as usize
                };
                if written == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                buf = &buf[written..];
            }
            Ok(())
        }
    }
    impl Drop for Conn {
        fn drop(&mut self) {
            // SAFETY: our own server-end handle; closed afterwards by `Owned`.
            unsafe { DisconnectNamedPipe(self.pipe.0) };
        }
    }

    pub struct Server {
        name: String,
        stop: Arc<AtomicBool>,
        accept: Option<JoinHandle<()>>,
    }

    impl Server {
        pub fn stop(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.accept.take() {
                // Wake the pending ConnectNamedPipe by connecting ourselves.
                wake_and_join(h, || {
                    drop(std::fs::OpenOptions::new().read(true).open(&self.name))
                });
            }
        }
    }

    pub fn serve_default(hub: &Arc<Hub>, mock: bool) -> io::Result<Server> {
        let sid = user_sid_string()?;
        let name = pipe_name(&sid, mock);
        let sd = Descriptor::for_user(&sid)?;
        let wname = wide(&name);
        // The first instance is created HERE, so a squatted name fails the start.
        let first = create_instance(&wname, &sd, true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (hub, flag) = (Arc::clone(hub), Arc::clone(&stop));
        let timeout_ms = hub.write_timeout().as_millis().min(u32::MAX as u128) as u32;
        let accept = std::thread::Builder::new()
            .name("tray-endpoint".into())
            .spawn(move || {
                let mut next = Some(first);
                while !flag.load(Ordering::SeqCst) {
                    let pipe = match next.take() {
                        Some(p) => p,
                        None => match create_instance(&wname, &sd, false) {
                            Ok(p) => p,
                            Err(e) => {
                                log!("gpuviewer-tray: live endpoint: {e}");
                                std::thread::sleep(std::time::Duration::from_secs(1));
                                continue;
                            }
                        },
                    };
                    let connected = wait_connect(&pipe);
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    if connected.is_err() {
                        continue;
                    }
                    let Ok(ev) = event() else { continue };
                    hub.subscribe(Conn {
                        pipe,
                        ev,
                        timeout_ms,
                    });
                }
            })?;
        Ok(Server {
            name,
            stop,
            accept: Some(accept),
        })
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;
    pub struct Server;
    impl Server {
        pub fn stop(self) {}
    }
    pub fn serve_default(_: &Arc<Hub>, _: bool) -> std::io::Result<Server> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirrored verbatim in crates/gui/src/livesource.rs: the viewer must look exactly
    /// where the tray serves.
    #[test]
    fn endpoint_naming_is_pinned() {
        assert_eq!(socket_name(false), "live.sock");
        assert_eq!(socket_name(true), "live-mock.sock");
        assert_eq!(
            socket_dir(Some("/run/user/1000".into()), Path::new("/tmp"), 1000),
            PathBuf::from("/run/user/1000/gpuviewer")
        );
        assert_eq!(
            socket_dir(Some("".into()), Path::new("/tmp"), 1000),
            PathBuf::from("/tmp/gpuviewer-1000"),
            "an empty runtime dir counts as unset"
        );
        assert_eq!(
            socket_dir(None, Path::new("/var/folders/x/T"), 501),
            PathBuf::from("/var/folders/x/T/gpuviewer-501")
        );
        assert_eq!(
            pipe_name("S-1-5-21-1-2-3-1001", false),
            r"\\.\pipe\gpuviewer-live-S-1-5-21-1-2-3-1001"
        );
        assert_eq!(
            pipe_name("S-1-5-21-1-2-3-1001", true),
            r"\\.\pipe\gpuviewer-live-S-1-5-21-1-2-3-1001-mock"
        );
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;
        use crate::broadcast::Kind;
        use std::io::{BufRead, BufReader};
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::time::Duration;

        fn scratch(name: &str) -> PathBuf {
            // Short: socket paths are capped at ~104 bytes on macOS.
            let d = std::env::temp_dir().join(format!("gvt-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            d
        }

        fn hub() -> Arc<Hub> {
            Hub::new(b"{\"v\":1,\"type\":\"hello\"}\n".to_vec())
        }

        fn read_line(r: &mut BufReader<UnixStream>) -> String {
            let mut s = String::new();
            r.read_line(&mut s).unwrap();
            s
        }

        #[test]
        fn the_socket_and_its_directory_are_private() {
            let dir = scratch("perm").join("gpuviewer");
            std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
            let path = dir.join(socket_name(false));
            let srv = serve_at(&hub(), &path).unwrap();
            let d = std::fs::metadata(&dir).unwrap();
            assert_eq!(d.mode() & 0o777, 0o700);
            let s = std::fs::symlink_metadata(&path).unwrap();
            assert_eq!(s.mode() & 0o777, 0o600);
            assert_eq!(s.uid(), imp::euid());
            srv.stop();
            assert!(!path.exists(), "the socket file is removed on stop");
            let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        }

        #[test]
        fn a_loose_directory_of_ours_is_tightened() {
            let dir = scratch("loose");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            imp::prepare_dir(&dir).unwrap();
            assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
            // A symlink standing in for the directory is refused, never followed.
            let link = scratch("link");
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            assert!(imp::prepare_dir(&link).is_err());
            let _ = std::fs::remove_file(&link);
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A crashed tray leaves its socket file behind: the next tray removes it (a
        /// connect is refused) and serves. A LIVE endpoint is never stolen, and a file
        /// that is not a socket is never deleted.
        #[test]
        fn a_stale_socket_is_replaced_but_a_live_one_or_a_plain_file_is_not() {
            let dir = scratch("stale");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = dir.join("live.sock");
            drop(UnixListener::bind(&path).unwrap()); // leaves the file, nobody listening
            assert!(path.exists());
            let srv = serve_at(&hub(), &path).unwrap();
            let mut r = BufReader::new(UnixStream::connect(&path).unwrap());
            assert_eq!(read_line(&mut r), "{\"v\":1,\"type\":\"hello\"}\n");

            let err = serve_at(&hub(), &path)
                .err()
                .expect("a live endpoint is not stolen");
            assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
            srv.stop();

            std::fs::write(&path, b"precious").unwrap();
            assert!(serve_at(&hub(), &path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"precious");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// End to end over a real socket: 3 viewers each get hello + latest frame +
        /// every later line; one hangs up and reconnects and repaints from the newest
        /// frame; a viewer that stops reading is dropped (EOF) without stalling the rest.
        #[test]
        fn fan_out_over_the_socket_with_reconnect_and_a_slow_viewer() {
            let dir = scratch("fan");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = dir.join("live.sock");
            let hub = Hub::with_limits(
                b"{\"v\":1,\"type\":\"hello\"}\n".to_vec(),
                8,
                Duration::from_secs(2),
            );
            let srv = serve_at(&hub, &path).unwrap();
            hub.publish(b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":1}", Kind::Frame);
            let mut viewers: Vec<_> = (0..3)
                .map(|_| BufReader::new(UnixStream::connect(&path).unwrap()))
                .collect();
            for v in &mut viewers {
                assert_eq!(read_line(v), "{\"v\":1,\"type\":\"hello\"}\n");
                assert_eq!(read_line(v), "{\"v\":1,\"type\":\"frame\",\"ts_ms\":1}\n");
            }
            // Subscriptions are registered by the accept thread: wait for all three.
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while hub.subscribers() < 3 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            hub.publish(b"{\"v\":1,\"type\":\"event\",\"kind\":\"x\"}", Kind::Other);
            for v in &mut viewers {
                assert_eq!(
                    read_line(v),
                    "{\"v\":1,\"type\":\"event\",\"kind\":\"x\"}\n"
                );
            }
            // Reconnect: the newest frame first.
            viewers.pop();
            hub.publish(b"{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}", Kind::Frame);
            let mut back = BufReader::new(UnixStream::connect(&path).unwrap());
            assert_eq!(read_line(&mut back), "{\"v\":1,\"type\":\"hello\"}\n");
            assert_eq!(
                read_line(&mut back),
                "{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}\n"
            );
            drop(back);
            assert_eq!(
                read_line(&mut viewers[0]),
                "{\"v\":1,\"type\":\"frame\",\"ts_ms\":2}\n"
            );

            // viewers[1] stops reading; big frames fill its socket buffer, then its queue.
            let big = format!(
                "{{\"v\":1,\"type\":\"frame\",\"ts_ms\":3,\"pad\":\"{}\"}}",
                "x".repeat(256 * 1024)
            );
            let t = std::time::Instant::now();
            for _ in 0..40 {
                hub.publish(big.as_bytes(), Kind::Frame);
                // viewers[0] keeps reading.
                assert!(read_line(&mut viewers[0]).len() > 256 * 1024);
                if hub.dropped_slow() > 0 {
                    break;
                }
            }
            assert!(t.elapsed() < Duration::from_secs(10));
            assert_eq!(hub.dropped_slow(), 1, "the stalled viewer was dropped");
            // Its connection ends (after what was already in flight).
            let mut stalled = viewers.remove(1);
            let mut sink = Vec::new();
            stalled
                .get_mut()
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let n = std::io::Read::read_to_end(&mut stalled, &mut sink);
            assert!(n.is_ok(), "EOF, not a hang: {n:?}");
            srv.stop();
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn our_own_peer_uid_is_seen() {
            let (a, _b) = UnixStream::pair().unwrap();
            assert_eq!(imp::peer_uid(&a).unwrap(), imp::euid());
        }
    }
}
