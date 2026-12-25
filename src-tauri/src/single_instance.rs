//! One FilePorter per data folder.
//!
//! A second copy (the icon double-clicked while the app is open) must not
//! start: it would run crash recovery on the first copy's operation in
//! progress, watch the same folders and listen for the same computers.
//!
//! The first copy holds an exclusive lock on `fileporter.lock` in the data
//! folder for as long as it runs (the OS drops it when the process ends,
//! crash included) and listens on a loopback port, written with a random
//! token to `fileporter.port`. A later copy that finds the lock taken
//! connects to that port, sends `show <token>` and exits; the first copy
//! then brings its window to the front.
//!
//! Instances with their own data folder (`FILEPORTER_DATA_DIR`, tests and
//! a second dev instance for sharing) have their own lock.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const LOCK_FILE: &str = "fileporter.lock";
pub const PORT_FILE: &str = "fileporter.port";

/// How long a second copy keeps trying to reach the first (which may be
/// starting up and not have written its port yet).
const HANDOVER_WAIT: Duration = Duration::from_secs(3);

type ShowFn = Box<dyn Fn() + Send + 'static>;

/// Result of [`acquire`].
pub enum Acquired {
    /// This is the only copy. Keep the [`Instance`] alive while running.
    Primary(Instance),
    /// Another copy holds the lock. `notified`: it got the request to show
    /// its window. Either way this copy should exit.
    Secondary { notified: bool },
}

/// The running copy's lock and handover listener.
pub struct Instance {
    _lock: File,
    on_show: Arc<Mutex<Option<ShowFn>>>,
}

impl Instance {
    /// What to do when another copy is started (bring the window forward).
    pub fn on_show(&self, f: impl Fn() + Send + 'static) {
        *self.on_show.lock().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(f));
    }
}

/// Take the single-instance lock in `dir`, or hand over to the copy that
/// has it. `Err` only if the lock itself can't be used (unusual file
/// systems): the caller then runs without one.
pub fn acquire(dir: &Path) -> io::Result<Acquired> {
    acquire_with(dir, HANDOVER_WAIT)
}

fn acquire_with(dir: &Path, wait: Duration) -> io::Result<Acquired> {
    std::fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(LOCK_FILE))?;
    #[allow(clippy::incompatible_msrv)] // File::try_lock: Rust 1.89
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Ok(Acquired::Secondary {
                notified: hand_over(dir, wait),
            });
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let on_show: Arc<Mutex<Option<ShowFn>>> = Arc::new(Mutex::new(None));
    // Without the listener a second copy still exits (the lock is what
    // matters); it just can't bring this window forward.
    if let Err(e) = listen(dir, on_show.clone()) {
        tracing::warn!(error = %e, "single-instance handover not available");
    }
    Ok(Acquired::Primary(Instance {
        _lock: file,
        on_show,
    }))
}

/// Listen on a loopback port and publish it (replacing a stale file left
/// by a copy that crashed).
fn listen(dir: &Path, on_show: Arc<Mutex<Option<ShowFn>>>) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let token = fp_core::ids::new_id("show");
    let tmp = dir.join(format!("{PORT_FILE}.tmp"));
    std::fs::write(&tmp, format!("{port} {token}\n"))?;
    // SAFE: renames FilePorter's own port file in its app-data folder
    std::fs::rename(&tmp, dir.join(PORT_FILE))?;
    let expected = format!("show {token}");
    std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if read_request(&stream).as_deref() == Some(expected.as_str()) {
                    let _ = (&stream).write_all(b"ok\n");
                    tracing::info!("another copy was started: showing the window");
                    if let Some(f) = on_show.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                        f();
                    }
                }
            }
        })?;
    Ok(())
}

fn read_request(stream: &TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    let mut line = String::new();
    // At most a short line: anything on this computer can connect.
    BufReader::new(io::Read::take(stream, 256))
        .read_line(&mut line)
        .ok()?;
    Some(line.trim_end().to_string())
}

/// Ask the running copy to show itself. Retries until `wait` passes: the
/// port file may be missing (first copy still starting) or stale.
fn hand_over(dir: &Path, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if try_hand_over(dir).is_some() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn try_hand_over(dir: &Path) -> Option<()> {
    let text = std::fs::read_to_string(dir.join(PORT_FILE)).ok()?;
    let (port, token) = text.trim().split_once(' ')?;
    let port: u16 = port.parse().ok()?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    stream
        .write_all(format!("show {token}\n").as_bytes())
        .ok()?;
    (read_request(&stream)? == "ok").then_some(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn wait_for(cond: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        cond()
    }

    #[test]
    fn second_copy_hands_over_to_the_first_and_exits() {
        let dir = tempfile::tempdir().unwrap();
        let Acquired::Primary(first) = acquire(dir.path()).unwrap() else {
            panic!("the first copy must get the lock");
        };
        let shown = Arc::new(AtomicUsize::new(0));
        let s = shown.clone();
        first.on_show(move || {
            s.fetch_add(1, Ordering::SeqCst);
        });

        let second = acquire(dir.path()).unwrap();
        assert!(matches!(second, Acquired::Secondary { notified: true }));
        assert!(wait_for(|| shown.load(Ordering::SeqCst) == 1));

        // Once the first copy is gone the lock is free again.
        drop(first);
        assert!(matches!(acquire(dir.path()).unwrap(), Acquired::Primary(_)));
    }

    #[test]
    fn stale_port_file_is_replaced_by_the_new_first_copy() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PORT_FILE), "1 show-stale\n").unwrap();
        let Acquired::Primary(_first) = acquire(dir.path()).unwrap() else {
            panic!("a stale port file must not block startup");
        };
        let text = std::fs::read_to_string(dir.path().join(PORT_FILE)).unwrap();
        assert!(!text.contains("show-stale"));
        assert!(matches!(
            acquire(dir.path()).unwrap(),
            Acquired::Secondary { notified: true }
        ));
    }

    #[test]
    fn second_copy_gives_up_on_an_unreachable_first_copy() {
        let dir = tempfile::tempdir().unwrap();
        // Lock held, but the port file points nowhere (or the wrong token).
        let holder = File::create(dir.path().join(LOCK_FILE)).unwrap();
        #[allow(clippy::incompatible_msrv)]
        holder.try_lock().unwrap();
        let unused = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = unused.local_addr().unwrap().port();
        drop(unused);
        std::fs::write(dir.path().join(PORT_FILE), format!("{port} show-x\n")).unwrap();

        let started = Instant::now();
        let got = acquire_with(dir.path(), Duration::from_millis(300)).unwrap();
        assert!(matches!(got, Acquired::Secondary { notified: false }));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn wrong_token_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let Acquired::Primary(first) = acquire(dir.path()).unwrap() else {
            panic!()
        };
        let shown = Arc::new(AtomicUsize::new(0));
        let s = shown.clone();
        first.on_show(move || {
            s.fetch_add(1, Ordering::SeqCst);
        });
        let text = std::fs::read_to_string(dir.path().join(PORT_FILE)).unwrap();
        let port: u16 = text.split(' ').next().unwrap().parse().unwrap();
        let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        c.write_all(b"show not-the-token\n").unwrap();
        assert_eq!(read_request(&c).as_deref(), Some(""));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(shown.load(Ordering::SeqCst), 0);
    }
}
