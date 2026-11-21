//! One launcher at a time: starting cherrypicker while it is open closes it, so one key
//! binding both opens and closes it. No daemon: the open launcher holds a lock and
//! listens on a socket next to it in `$XDG_RUNTIME_DIR`; a new one that finds the lock
//! taken connects to the socket, which tells the open one to close, and exits.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::FlockOperation;

const LOCK: &str = "cherrypicker.lock";
const SOCKET: &str = "cherrypicker.sock";

/// How long to keep trying when the lock is taken but the socket does not answer: the
/// open launcher takes the lock before it listens, and removes the socket before it
/// lets go of the lock.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(500);
const RETRY_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug)]
pub enum Instance {
    /// No launcher was open; this one is, for as long as the guard lives.
    First(Guard),
    /// A launcher was open and has been told to close.
    ClosedOther,
}

/// The open launcher's claim. A connection to `listener` asks it to close.
#[derive(Debug)]
pub struct Guard {
    pub listener: UnixListener,
    socket: PathBuf,
    /// Held for the guard's life; the kernel lets go of it if the process dies.
    _lock: File,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Still under the lock: fields drop after this.
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Becomes the open launcher in `dir`, or closes the one that is.
pub fn claim(dir: &Path) -> io::Result<Instance> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(LOCK))?;
    let socket = dir.join(SOCKET);
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    loop {
        match rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                // A launcher that crashed leaves its socket behind; the lock says
                // nobody listens on it.
                match std::fs::remove_file(&socket) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {}
                }
                let listener = UnixListener::bind(&socket)?;
                return Ok(Instance::First(Guard { listener, socket, _lock: lock }));
            }
            Err(rustix::io::Errno::WOULDBLOCK) => {}
            Err(error) => return Err(error.into()),
        }
        match UnixStream::connect(&socket) {
            Ok(_) => return Ok(Instance::ClosedOther),
            // Between taking the lock and listening, or between removing the socket
            // and letting go of the lock.
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(RETRY_INTERVAL),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(dir: &Path) -> Guard {
        match claim(dir).expect("claim") {
            Instance::First(guard) => guard,
            Instance::ClosedOther => panic!("no launcher is open"),
        }
    }

    #[test]
    fn a_second_launcher_tells_the_open_one_to_close() {
        let dir = tempfile::tempdir().expect("temp dir");
        let open = first(dir.path());
        assert!(matches!(claim(dir.path()).expect("claim"), Instance::ClosedOther));
        open.listener.set_nonblocking(true).expect("non-blocking");
        assert!(open.listener.accept().is_ok(), "the open launcher hears about it");
    }

    #[test]
    fn a_closed_launcher_is_not_in_the_way() {
        let dir = tempfile::tempdir().expect("temp dir");
        drop(first(dir.path()));
        assert!(!dir.path().join(SOCKET).exists());
        drop(first(dir.path()));
    }

    #[test]
    fn a_crashed_launchers_socket_is_not_in_the_way() {
        let dir = tempfile::tempdir().expect("temp dir");
        // Bound and never removed, with no lock held: what a crash leaves.
        drop(UnixListener::bind(dir.path().join(SOCKET)).expect("bind"));
        let open = first(dir.path());
        assert!(matches!(claim(dir.path()).expect("claim"), Instance::ClosedOther));
        drop(open);
    }
}
