//! Reports in and out of a raw HID node.
//!
//! There is no way to write arbitrary bytes: [`Port::write`] takes a frame that a protocol
//! crate has cleared for sending, and nothing else.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

/// A frame that its protocol has checked and allows to be sent. Each protocol says so for
/// its own frames, in its own module.
pub trait Cleared {
    fn bytes(&self) -> &[u8];
}

/// The writing side of a raw HID node, for a controller that is told things and not asked.
/// Nothing is read: what the controller reports about its sticks and buttons stays unseen.
pub struct Out {
    file: File,
}

impl Out {
    pub fn open(node: &Path) -> io::Result<Out> {
        Ok(Out { file: OpenOptions::new().write(true).open(node)? })
    }

    /// Write one report.
    pub fn write(&mut self, frame: &impl Cleared) -> io::Result<()> {
        self.file.write_all(frame.bytes())
    }
}

pub struct Port {
    file: File,
    last_write: Option<Instant>,
}

impl Port {
    pub fn open(node: &Path) -> io::Result<Port> {
        Ok(Port { file: OpenOptions::new().read(true).write(true).open(node)?, last_write: None })
    }

    /// Write one report, no sooner than `gap` after the previous one.
    pub fn write(&mut self, frame: &impl Cleared, gap: Duration) -> io::Result<()> {
        if let Some(last) = self.last_write {
            let since = last.elapsed();
            if since < gap {
                thread::sleep(gap - since);
            }
        }
        let result = self.file.write_all(frame.bytes());
        self.last_write = Some(Instant::now());
        result
    }

    /// The next report, or `None` when none arrives in time or the device is gone.
    ///
    /// The wait is done here and not in a thread of its own: a thread that waits for a
    /// device that says nothing would outlive the port.
    pub fn read(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut wait = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // What is left is rounded up, so that a wait never ends before its time.
            let ms = left.as_micros().div_ceil(1_000).min(i32::MAX as u128) as libc::c_int;
            // SAFETY: `wait` is one valid entry and stays alive for the call.
            let ready = unsafe { libc::poll(&mut wait, 1, ms) };
            if ready < 0 {
                // A signal arrived; the wait goes on for what is left of it.
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted && Instant::now() < end {
                    continue;
                }
                return None;
            }
            if ready == 0 || wait.revents & libc::POLLIN == 0 {
                return None;
            }
            let mut report = [0u8; 1024];
            match self.file.read(&mut report) {
                Ok(0) => return None,
                Ok(n) => return Some(report[..n].to_vec()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bytes(Vec<u8>);
    impl Cleared for Bytes {
        fn bytes(&self) -> &[u8] {
            &self.0
        }
    }

    /// A port on a file that behaves like a device for what is tested: a named pipe that is
    /// opened for both directions, so what is written comes back.
    fn port() -> (Port, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "pad-haptics-port-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: `name` is a valid path for the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        (Port::open(&path).unwrap(), path)
    }

    #[test]
    fn a_read_waits_no_longer_than_it_is_given_and_leaves_no_thread_behind() {
        let (mut port, path) = port();
        let started = Instant::now();
        assert_eq!(port.read(Duration::from_millis(30)), None);
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(30) && waited < Duration::from_millis(300), "{waited:?}");
        assert_eq!(port.read(Duration::ZERO), None, "and not at all when given no time");

        port.write(&Bytes(vec![1, 2, 3]), Duration::ZERO).unwrap();
        assert_eq!(port.read(Duration::from_millis(100)), Some(vec![1, 2, 3]));
        assert_eq!(port.read(Duration::from_millis(1)), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn writes_keep_their_distance() {
        let (mut port, path) = port();
        let started = Instant::now();
        port.write(&Bytes(vec![1]), Duration::from_millis(40)).unwrap();
        assert!(started.elapsed() < Duration::from_millis(30), "the first one goes at once");
        port.write(&Bytes(vec![2]), Duration::from_millis(40)).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(40));
        std::fs::remove_file(path).unwrap();
    }
}
