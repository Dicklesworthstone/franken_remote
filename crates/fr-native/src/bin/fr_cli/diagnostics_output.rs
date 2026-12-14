//! Private, atomic publication of one completed local diagnostic bundle.
use super::Failure;
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

fn io_error() -> Failure {
    Failure::new(
        "diagnostics_io_failed",
        "Could not publish the diagnostic bundle. Check directory permissions and available space.",
        1,
    )
}

fn unsafe_path() -> Failure {
    Failure::new(
        "diagnostics_unsafe_path",
        "Use a regular file in a directory protected against replacement by other users.",
        1,
    )
}

fn check_destination(dir: &rustix::fd::OwnedFd, name: &OsStr) -> Result<(), Failure> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => {
            // Preserve the write permission required by the old in-place writer.
            fs::accessat(dir, name, fs::Access::WRITE_OK, AtFlags::EACCESS).map_err(|_| io_error())
        }
        Ok(_) => Err(unsafe_path()),
        Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(_) => Err(io_error()),
    }
}

pub(super) fn write_private_regular_file(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    publish(path, |file| file.write_all(bytes))
}

fn publish(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<(), Failure> {
    let parent = path.parent().ok_or_else(unsafe_path)?;
    let name = path.file_name().ok_or_else(unsafe_path)?;
    let dir = fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| io_error())?;
    // A foreign writer must not be able to replace the staging entry between
    // the exclusive create and rename. A sticky temporary directory is fine.
    let stat = fs::fstat(&dir).map_err(|_| io_error())?;
    if (stat.st_uid != 0 && stat.st_uid != rustix::process::geteuid().as_raw())
        || (stat.st_mode & 0o022 != 0 && stat.st_mode & 0o1000 == 0)
    {
        return Err(unsafe_path());
    }
    check_destination(&dir, name)?;
    for _ in 0..32 {
        let sequence = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let temporary = format!(".fr-diagnostics-{}-{sequence}", std::process::id());
        if name == OsStr::new(&temporary) {
            continue;
        }
        let fd = match fs::openat(
            &dir,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::EXIST) => continue,
            Err(_) => return Err(io_error()),
        };
        let mut file = File::from(fd);
        let result = (|| {
            write(&mut file)
                .and_then(|()| file.sync_all())
                .map_err(|_| io_error())?;
            // Never open, truncate or follow the destination. Rename swaps a
            // directory entry, leaving existing descriptors and hard links intact.
            check_destination(&dir, name)?;
            fs::renameat(&dir, temporary.as_str(), &dir, name).map_err(|_| io_error())
        })();
        if let Err(error) = result {
            let _ = fs::unlinkat(&dir, temporary.as_str(), AtFlags::empty());
            return Err(error);
        }
        return fs::fsync(&dir).map_err(|_| Failure::new(
            "diagnostics_durability_unconfirmed",
            "The private diagnostic bundle was published. Directory synchronization failed, so crash durability is unconfirmed.",
            1,
        ));
    }
    Err(io_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink},
        path::PathBuf,
        sync::mpsc,
        thread,
        time::Duration,
    };

    fn destination() -> PathBuf {
        loop {
            let sequence = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("fr-diag-export-{}-{sequence}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir.join("bundle.json"),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create fixture directory: {error}"),
            }
        }
    }

    #[test]
    fn replacement_is_private_and_preserves_other_hard_links() {
        let path = destination();
        write_private_regular_file(&path, b"first").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let alias = path.with_file_name("alias");
        std::fs::hard_link(&path, &alias).unwrap();
        write_private_regular_file(&path, b"new private bundle").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"new private bundle");
        assert_eq!(std::fs::read(alias).unwrap(), b"first");
    }

    #[test]
    fn special_entries_are_refused_without_opening_a_fifo_for_writing() {
        let path = destination();
        // POSIX mkfifo(1) creates a real FIFO on Apple targets too; rustix's
        // mkfifoat/mknodat wrappers are unavailable there.
        let made = std::process::Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_fifo()
        );
        let fifo = path.clone();
        let (done, result) = mpsc::channel();
        let worker = thread::spawn(move || {
            done.send(
                write_private_regular_file(&fifo, b"unused")
                    .unwrap_err()
                    .code,
            )
            .unwrap();
        });
        assert_eq!(
            result.recv_timeout(Duration::from_secs(2)).unwrap(),
            "diagnostics_unsafe_path"
        );
        worker.join().unwrap();
        let link = path.with_file_name("link");
        let target = path.with_file_name("target");
        std::fs::write(&target, b"retained").unwrap();
        symlink(&target, &link).unwrap();
        assert_eq!(
            write_private_regular_file(&link, b"bad").unwrap_err().code,
            "diagnostics_unsafe_path"
        );
        assert_eq!(std::fs::read(target).unwrap(), b"retained");
        assert!(std::fs::symlink_metadata(link).unwrap().is_symlink());
    }

    #[test]
    fn failed_staged_write_preserves_the_previous_bundle_and_removes_partial_bytes() {
        let path = destination();
        write_private_regular_file(&path, b"complete").unwrap();
        let result = publish(&path, |file| {
            file.write_all(b"incomplete")?;
            Err(io::Error::other("injected write failure"))
        });
        assert_eq!(result.unwrap_err().code, "diagnostics_io_failed");
        assert_eq!(std::fs::read(&path).unwrap(), b"complete");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn concurrent_writers_publish_complete_independent_files() {
        let path = destination();
        write_private_regular_file(&path, b"old").unwrap();
        let (staged, ready) = mpsc::channel();
        let mut writers = Vec::new();
        for byte in *b"ab" {
            let (go, wait) = mpsc::channel();
            let staged = staged.clone();
            let path = path.clone();
            writers.push((
                go,
                thread::spawn(move || {
                    publish(&path, |file| {
                        file.write_all(&[byte; 256])?;
                        staged.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(5)).unwrap();
                        file.write_all(&[byte; 256])
                    })
                    .unwrap()
                }),
            ));
        }
        for _ in &writers {
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        for ((go, writer), byte) in writers.into_iter().zip(*b"ab") {
            go.send(()).unwrap();
            writer.join().unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), [byte; 512]);
        }
    }

    #[test]
    fn a_symlink_appearing_during_export_refuses_publication() {
        let path = destination();
        let target = path.with_file_name("target");
        std::fs::write(&target, b"retained").unwrap();
        let result = publish(&path, |file| {
            file.write_all(b"bundle")?;
            symlink(&target, &path)
        });
        assert_eq!(result.unwrap_err().code, "diagnostics_unsafe_path");
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(std::fs::read(target).unwrap(), b"retained");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2
        );
    }
}
