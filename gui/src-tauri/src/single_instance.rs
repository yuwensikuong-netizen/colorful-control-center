use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tracing::warn;

const SOCKET_FILE_NAME: &str = "colorful-control-center.sock";
const CMD_SHOW: &[u8] = b"SHOW\n";
const CMD_PING: &[u8] = b"PING\n";
const RESP_OK: &str = "OK";
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ACQUIRE_ATTEMPTS: usize = 3;

#[derive(Debug)]
pub enum AcquireOutcome {
    Primary(SingleInstanceGuard),
    AlreadyRunning,
}

#[derive(Debug)]
pub struct SingleInstanceGuard {
    socket_path: PathBuf,
    socket_identity: Option<(u64, u64)>,
    listener: Option<UnixListener>,
    shutdown: Arc<AtomicBool>,
    thread_handle: Option<JoinHandle<()>>,
}

impl SingleInstanceGuard {
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn start_listener<F>(&mut self, on_show: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        let Some(listener) = self.listener.take() else {
            return;
        };
        let shutdown = Arc::clone(&self.shutdown);
        let handle = thread::Builder::new()
            .name("single-instance".to_string())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    match incoming {
                        Ok(mut stream) => {
                            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                            let mut line = String::new();
                            let read_ok = {
                                let mut reader = BufReader::new(&stream);
                                reader.read_line(&mut line).is_ok()
                            };
                            if read_ok {
                                match line.trim() {
                                    // Normal relaunch: raise the existing window.
                                    "SHOW" => {
                                        on_show();
                                        let _ = stream.write_all(b"OK\n");
                                        let _ = stream.flush();
                                    }
                                    // Silent relaunch (--minimized autostart): acknowledge only, never steal focus.
                                    "PING" => {
                                        let _ = stream.write_all(b"OK\n");
                                        let _ = stream.flush();
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Err(e) => {
                            if shutdown.load(Ordering::SeqCst) {
                                break;
                            }
                            warn!("Single-instance accept error: {e}");
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .ok();
        self.thread_handle = handle;
    }

    pub fn shutdown(&mut self) {
        let already_stopped = self.shutdown.swap(true, Ordering::SeqCst);
        self.listener.take();
        if !already_stopped {
            if let Some(handle) = self.thread_handle.take() {
                // Wake blocking accept() loop cleanly without polling.
                let _ = UnixStream::connect(&self.socket_path);
                let _ = handle.join();
            }
        }
        // Hold the advisory lock and verify inode identity so shutdown never removes a successor's socket.
        let _lock = acquire_lock_file(&self.socket_path).ok();
        remove_socket_if_matching(&self.socket_path, self.socket_identity);
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn current_uid() -> u32 {
    if let Ok(meta) = fs::metadata("/proc/self") {
        return meta.uid();
    }
    std::env::var("UID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
}

pub fn resolve_socket_path_with(xdg_runtime_dir: Option<&Path>, uid: u32) -> PathBuf {
    if let Some(dir) = xdg_runtime_dir {
        if !dir.as_os_str().is_empty() && dir.is_dir() {
            return dir.join(SOCKET_FILE_NAME);
        }
    }
    PathBuf::from(format!("/tmp/colorful-control-center-{uid}.sock"))
}

pub fn default_socket_path() -> PathBuf {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    resolve_socket_path_with(xdg.as_deref(), current_uid())
}

/// `activate_existing`: true = raise the already-running window (normal launch);
/// false = only detect it silently (`--minimized` autostart launch).
pub fn acquire_default(activate_existing: bool) -> io::Result<AcquireOutcome> {
    acquire_at(&default_socket_path(), activate_existing)
}

fn lock_path_for(socket_path: &Path) -> PathBuf {
    socket_path.with_extension("lock")
}

/// Acquire an exclusive flock on `<socket>.lock` (mode 0600).
/// The lock file is intentionally never unlinked so concurrent processes always synchronize on the same inode.
fn acquire_lock_file(socket_path: &Path) -> io::Result<File> {
    let lock_path = lock_path_for(socket_path);
    if let Ok(meta) = fs::symlink_metadata(&lock_path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "refusing to open symlinked single-instance lock file",
            ));
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(&lock_path)?;
    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
    file.lock()?;
    Ok(file)
}

enum ProbeResult {
    ActivatedExisting,
    StaleOrMissing,
    PeerAliveNoAck(io::Error),
}

fn probe_existing_instance(path: &Path, activate_existing: bool) -> ProbeResult {
    match UnixStream::connect(path) {
        Ok(mut stream) => {
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            let cmd = if activate_existing { CMD_SHOW } else { CMD_PING };
            if let Err(e) = stream.write_all(cmd).and_then(|_| stream.flush()) {
                return ProbeResult::PeerAliveNoAck(e);
            }
            let mut line = String::new();
            let mut reader = BufReader::new(&stream);
            match reader.read_line(&mut line) {
                Ok(n) if n > 0 && line.trim() == RESP_OK => ProbeResult::ActivatedExisting,
                Ok(_) => ProbeResult::PeerAliveNoAck(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "existing instance closed connection without OK",
                )),
                Err(e) => ProbeResult::PeerAliveNoAck(e),
            }
        }
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            ProbeResult::StaleOrMissing
        }
        Err(e) => ProbeResult::PeerAliveNoAck(e),
    }
}

fn remove_socket_if_present(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_socket() {
            let _ = fs::remove_file(path);
        }
    }
}

fn remove_socket_if_matching(path: &Path, expected_identity: Option<(u64, u64)>) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            return;
        }
        if let Some((dev, ino)) = expected_identity {
            if (meta.dev(), meta.ino()) != (dev, ino) {
                return;
            }
        }
        let _ = fs::remove_file(path);
    }
}

pub fn acquire_at(path: &Path, activate_existing: bool) -> io::Result<AcquireOutcome> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut last_err: Option<io::Error> = None;

    for attempt in 0..MAX_ACQUIRE_ATTEMPTS {
        // Serialize probe -> remove stale -> bind across concurrent launches using flock.
        // The lock is dropped immediately after bind (or probe) so the winner can start its listener
        // without blocking peers waiting to send SHOW.
        let lock_file = acquire_lock_file(path)?;
        match probe_existing_instance(path, activate_existing) {
            ProbeResult::ActivatedExisting => {
                drop(lock_file);
                return Ok(AcquireOutcome::AlreadyRunning);
            }
            ProbeResult::StaleOrMissing => {
                // Under the exclusive lock, only a verified dead Unix socket can be unlinked.
                remove_socket_if_present(path);
                match UnixListener::bind(path) {
                    Ok(listener) => {
                        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                        let socket_identity = fs::symlink_metadata(path)
                            .ok()
                            .map(|m| (m.dev(), m.ino()));
                        drop(lock_file);
                        return Ok(AcquireOutcome::Primary(SingleInstanceGuard {
                            socket_path: path.to_path_buf(),
                            socket_identity,
                            listener: Some(listener),
                            shutdown: Arc::new(AtomicBool::new(false)),
                            thread_handle: None,
                        }));
                    }
                    Err(e) if e.kind() == ErrorKind::AddrInUse => {
                        drop(lock_file);
                        last_err = Some(e);
                        thread::sleep(Duration::from_millis(40));
                        continue;
                    }
                    Err(e) => {
                        drop(lock_file);
                        return Err(e);
                    }
                }
            }
            ProbeResult::PeerAliveNoAck(e) => {
                // Never unlink a socket whose peer accepted a connection or returned a non-stale error.
                drop(lock_file);
                last_err = Some(e);
                if attempt + 1 < MAX_ACQUIRE_ATTEMPTS {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            ErrorKind::Other,
            "failed to acquire single-instance socket after retries",
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Barrier, Mutex};

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ccc-si-{}-{}-{}",
                std::process::id(),
                label,
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn sock(&self) -> PathBuf {
            self.path.join("app.sock")
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn second_instance_gets_already_running_and_notifies_primary() {
        let dir = TempDirGuard::new("second");
        let sock = dir.sock();

        let mut primary = match acquire_at(&sock, true).expect("primary acquire") {
            AcquireOutcome::Primary(guard) => guard,
            AcquireOutcome::AlreadyRunning => panic!("expected Primary on fresh socket"),
        };
        let show_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&show_count);
        primary.start_listener(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        let second = acquire_at(&sock, true).expect("second acquire");
        assert!(
            matches!(second, AcquireOutcome::AlreadyRunning),
            "second instance must receive AlreadyRunning"
        );
        assert_eq!(show_count.load(Ordering::SeqCst), 1);

        drop(primary);
        assert!(!sock.exists(), "socket must be removed after drop");
    }

    #[test]
    fn silent_ping_returns_already_running_without_activating_window() {
        let dir = TempDirGuard::new("ping");
        let sock = dir.sock();

        let mut primary = match acquire_at(&sock, true).expect("primary acquire") {
            AcquireOutcome::Primary(guard) => guard,
            AcquireOutcome::AlreadyRunning => panic!("expected Primary on fresh socket"),
        };
        let show_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&show_count);
        primary.start_listener(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        // --minimized relaunch: must be recognised as duplicate but must NOT raise the window.
        let silent = acquire_at(&sock, false).expect("silent acquire");
        assert!(matches!(silent, AcquireOutcome::AlreadyRunning));
        assert_eq!(show_count.load(Ordering::SeqCst), 0, "PING must not fire on_show");

        // Normal relaunch still raises it exactly once.
        let loud = acquire_at(&sock, true).expect("loud acquire");
        assert!(matches!(loud, AcquireOutcome::AlreadyRunning));
        assert_eq!(show_count.load(Ordering::SeqCst), 1);

        drop(primary);
        assert!(!sock.exists());
    }

    #[test]
    fn stale_socket_auto_recovers_and_binds() {
        let dir = TempDirGuard::new("stale");
        let sock = dir.sock();

        // Create a real stale socket file by binding and dropping without unlinking.
        let stale_listener = UnixListener::bind(&sock).expect("bind stale listener");
        drop(stale_listener);
        assert!(sock.exists(), "stale socket file should remain on disk");

        let mut recovered = match acquire_at(&sock, true).expect("recover stale socket") {
            AcquireOutcome::Primary(guard) => guard,
            AcquireOutcome::AlreadyRunning => panic!("stale socket must recover as Primary"),
        };
        let activated = Arc::new(AtomicUsize::new(0));
        let act_clone = Arc::clone(&activated);
        recovered.start_listener(move || {
            act_clone.fetch_add(1, Ordering::SeqCst);
        });

        // Confirm recovered instance actively responds to subsequent instances.
        let next = acquire_at(&sock, true).expect("connect to recovered primary");
        assert!(matches!(next, AcquireOutcome::AlreadyRunning));
        assert_eq!(activated.load(Ordering::SeqCst), 1);

        drop(recovered);
        assert!(!sock.exists());
    }

    #[test]
    fn concurrent_acquire_on_stale_socket_elects_exactly_one_primary() {
        const THREADS: usize = 12;

        for round in 0..3 {
            let dir = TempDirGuard::new(&format!("race{round}"));
            let sock = dir.sock();

            // Seed a genuine stale socket file on disk.
            let stale_listener = UnixListener::bind(&sock).expect("bind stale listener");
            drop(stale_listener);
            assert!(sock.exists());

            let barrier = Arc::new(Barrier::new(THREADS));
            let primary_count = Arc::new(AtomicUsize::new(0));
            let already_running_count = Arc::new(AtomicUsize::new(0));
            let show_count = Arc::new(AtomicUsize::new(0));
            let primary_guards = Arc::new(Mutex::new(Vec::<SingleInstanceGuard>::new()));

            let mut handles = Vec::with_capacity(THREADS);
            for _ in 0..THREADS {
                let b = Arc::clone(&barrier);
                let s = sock.clone();
                let pc = Arc::clone(&primary_count);
                let arc = Arc::clone(&already_running_count);
                let sc = Arc::clone(&show_count);
                let guards = Arc::clone(&primary_guards);

                handles.push(thread::spawn(move || {
                    b.wait();
                    match acquire_at(&s, true).expect("acquire_at must succeed under concurrent race") {
                        AcquireOutcome::Primary(mut guard) => {
                            let counter = Arc::clone(&sc);
                            guard.start_listener(move || {
                                counter.fetch_add(1, Ordering::SeqCst);
                            });
                            pc.fetch_add(1, Ordering::SeqCst);
                            guards.lock().expect("lock guards").push(guard);
                        }
                        AcquireOutcome::AlreadyRunning => {
                            arc.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }));
            }

            for handle in handles {
                handle.join().expect("worker thread panicked");
            }

            assert_eq!(
                primary_count.load(Ordering::SeqCst),
                1,
                "round {round}: exactly one Primary must win on stale socket"
            );
            assert_eq!(
                already_running_count.load(Ordering::SeqCst),
                THREADS - 1,
                "round {round}: all other threads must get AlreadyRunning"
            );
            assert_eq!(
                show_count.load(Ordering::SeqCst),
                THREADS - 1,
                "round {round}: primary must receive SHOW from every secondary instance"
            );
            assert!(
                sock.exists(),
                "round {round}: active socket must stay present while Primary guard is alive"
            );

            // Drop the Primary guard and verify socket cleanup.
            primary_guards.lock().expect("lock guards").clear();
            assert!(
                !sock.exists(),
                "round {round}: socket must be cleaned up after Primary drops"
            );
        }
    }

    #[test]
    fn drop_and_shutdown_clean_up_socket_file() {
        let dir = TempDirGuard::new("cleanup");
        let sock = dir.sock();

        // Case 1: Drop without starting listener
        {
            let guard = match acquire_at(&sock, true).expect("acquire 1") {
                AcquireOutcome::Primary(g) => g,
                AcquireOutcome::AlreadyRunning => panic!("expected Primary"),
            };
            assert!(sock.exists());
            let mode = fs::symlink_metadata(&sock).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "socket permissions should be owner-only 0600");
            let lock_mode = fs::symlink_metadata(lock_path_for(&sock))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                lock_mode, 0o600,
                "lock file permissions should be owner-only 0600"
            );
            assert_eq!(guard.socket_path(), sock.as_path());
        }
        assert!(!sock.exists(), "socket must be removed on Drop");

        // Case 2: Explicit shutdown after starting listener
        let mut guard = match acquire_at(&sock, true).expect("acquire 2") {
            AcquireOutcome::Primary(g) => g,
            AcquireOutcome::AlreadyRunning => panic!("expected Primary after cleanup"),
        };
        guard.start_listener(|| {});
        assert!(sock.exists());
        guard.shutdown();
        assert!(!sock.exists(), "socket must be removed on shutdown()");
    }

    #[test]
    fn resolve_socket_path_uses_xdg_or_tmp_fallback() {
        let dir = TempDirGuard::new("xdg");
        assert_eq!(
            resolve_socket_path_with(Some(&dir.path), 1000),
            dir.path.join(SOCKET_FILE_NAME)
        );
        assert_eq!(
            resolve_socket_path_with(None, 1000),
            PathBuf::from("/tmp/colorful-control-center-1000.sock")
        );
        let missing = dir.path.join("does-not-exist");
        assert_eq!(
            resolve_socket_path_with(Some(&missing), 1001),
            PathBuf::from("/tmp/colorful-control-center-1001.sock")
        );
    }
}
