//! Only one Lancer per data directory: two instances would fight over the same network ports and
//! announce the same identity, which makes the contact list flicker.
//!
//! An exclusive lock on `lancer.lock` inside the data directory is held for the life of the process
//! and released by the OS when it exits, even after a crash, so a stale lock cannot happen.
//! Different data directories (`LANCER_DIR`, used for testing) can run side by side.
//!
//! A second instance does not bother the user: it asks the running one to show its window
//! (`ask_to_show`) and exits. The running instance listens on a loopback port that it records in
//! `lancer.port` (`serve`). If the first instance does not answer within a second the second one
//! just exits quietly.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

use fs2::FileExt;

/// Holds the lock while alive.
pub struct Lock {
    _file: File,
}

/// `Ok(Some(lock))` when we are the only instance, `Ok(None)` when another one already runs.
pub fn acquire(dir: &Path) -> io::Result<Option<Lock>> {
    std::fs::create_dir_all(dir)?;
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lancer.lock"))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(Lock { _file: file })),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(None),
        Err(e) => Err(e),
    }
}

fn port_file(dir: &Path) -> PathBuf {
    dir.join("lancer.port")
}

/// First instance: listen on a loopback port (written to `lancer.port`) and call `on_show` from
/// a background thread whenever another instance asks us to show the window.
#[cfg_attr(target_os = "android", allow(dead_code))] // desktop only
pub fn serve(dir: &Path, on_show: impl Fn() + Send + 'static) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    std::fs::write(port_file(dir), listener.local_addr()?.port().to_string())?;
    std::thread::Builder::new().name("single-instance".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            handle(conn, &on_show);
        }
    })?;
    Ok(())
}

fn handle(conn: TcpStream, on_show: &dyn Fn()) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
    let mut line = String::new();
    if BufReader::new(&conn).read_line(&mut line).is_ok() && line.trim() == "show" {
        on_show();
        let _ = (&conn).write_all(b"ok\n");
    }
}

/// Second instance: ask the running one to show its window. True if it answered.
pub fn ask_to_show(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(port_file(dir)) else { return false };
    let Ok(port) = text.trim().parse::<u16>() else { return false };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut conn) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else { return false };
    let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
    if conn.write_all(b"show\n").is_err() {
        return false;
    }
    let mut reply = String::new();
    BufReader::new(&conn).read_line(&mut reply).is_ok() && reply.trim() == "ok"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lancer-lock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn second_instance_is_refused_until_the_first_exits() {
        let d = tmp("one");
        let first = acquire(&d).unwrap().expect("first instance gets the lock");
        assert!(acquire(&d).unwrap().is_none(), "second instance must be refused");
        drop(first);
        assert!(acquire(&d).unwrap().is_some(), "lock is free again");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn different_directories_do_not_conflict() {
        let (a, b) = (tmp("a"), tmp("b"));
        let _l1 = acquire(&a).unwrap().unwrap();
        let _l2 = acquire(&b).unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn ask_to_show_reaches_the_serving_instance() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let d = tmp("serve");
        std::fs::create_dir_all(&d).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        serve(&d, move || { h.fetch_add(1, Ordering::SeqCst); }).unwrap();
        assert!(ask_to_show(&d));
        assert!(ask_to_show(&d));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ask_to_show_fails_quietly_without_a_valid_port_file() {
        let d = tmp("noport");
        std::fs::create_dir_all(&d).unwrap();
        assert!(!ask_to_show(&d), "missing port file");
        std::fs::write(port_file(&d), "not a port").unwrap();
        assert!(!ask_to_show(&d), "garbage port file");
        let _ = std::fs::remove_dir_all(&d);
    }
}
