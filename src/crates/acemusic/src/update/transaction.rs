//! An executable backup is keyed by the digest of the executable it can roll
//! back. Writing that backup before promotion cannot invalidate the rollback
//! of the still-running version if promotion fails or the process stops.
use anyhow::{Context, Result, bail};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
};

use super::artifact::replace_executable;

pub struct Transaction<'a> {
    installed: &'a Path,
    _lock: File,
}

impl<'a> Transaction<'a> {
    /// Takes a nonblocking lock; all updater and rollback paths must take it.
    pub fn begin(installed: &'a Path) -> Result<Self> {
        let lock = installed.with_extension("update.lock");
        if fs::symlink_metadata(&lock).is_ok_and(|data| !data.is_file()) {
            bail!("CLI update lock is not a regular file");
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)?;
        FileExt::try_lock_exclusive(&lock).context("Another CLI update is in progress")?;
        Ok(Self {
            installed,
            _lock: lock,
        })
    }

    /// Takes a verified, executable candidate already staged beside the
    /// installed binary. The current executable is never removed first.
    pub fn install(&self, candidate: &Path) -> Result<()> {
        let mut staged = regular(candidate)?;
        let next = digest(&mut staged)?;
        #[cfg(unix)]
        staged.sync_all().context("Could not flush the staged CLI")?;
        drop(staged);
        let before = digest(&mut regular(self.installed)?)?;
        if next == before {
            bail!("This CLI executable is already installed");
        }
        let backup = self.backup(&next);
        if fs::symlink_metadata(&backup).is_ok_and(|data| !data.is_file()) {
            bail!("CLI rollback backup is not a regular file");
        }
        let temp = self.temp_path();
        let result = (|| -> Result<()> {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
            writeln!(file, "{before}")?;
            io::copy(&mut regular(self.installed)?, &mut file)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, &backup).context("Could not save the rollback backup")?;
            #[cfg(unix)]
            sync_parent(&backup)?;
            replace_executable(candidate, self.installed)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    pub fn rollback(&self) -> Result<()> {
        let current = digest(&mut regular(self.installed)?)?;
        let mut backup = BufReader::new(
            regular(&self.backup(&current)).context("No rollback backup for the current CLI")?,
        );
        let mut header = [0; 65];
        backup.read_exact(&mut header)?;
        if header[64] != b'\n' || !header[..64].iter().all(u8::is_ascii_hexdigit) {
            bail!("Invalid CLI rollback backup");
        }
        let expected = std::str::from_utf8(&header[..64])?;
        let temp = self.temp_path();
        let result = (|| -> Result<()> {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
            let length = io::copy(&mut backup.by_ref().take(256 * 1024 * 1024 + 1), &mut file)?;
            if length == 0 || length > 256 * 1024 * 1024 {
                bail!("CLI rollback backup size is out of range");
            }
            file.sync_all()?;
            drop(file);
            let actual = digest(&mut regular(&temp)?)?;
            if !actual.eq_ignore_ascii_case(expected) {
                bail!("CLI rollback backup checksum does not match");
            }
            let permissions = fs::metadata(self.installed)?.permissions();
            fs::set_permissions(&temp, permissions)?;
            replace_executable(&temp, self.installed)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    fn backup(&self, digest: &str) -> PathBuf {
        self.installed.with_extension(format!("previous-{digest}"))
    }

    fn temp_path(&self) -> PathBuf {
        self.installed
            .with_extension(format!("update-{}", uuid::Uuid::new_v4()))
    }
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)?
        .sync_all()
        .context("Could not flush the rollback backup directory")
}

fn regular(path: &Path) -> Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        bail!("Not a regular CLI file: {}", path.display());
    }
    Ok(File::open(path)?)
}

fn digest(reader: &mut impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let bytes = reader.read(&mut buffer)?;
        if bytes == 0 {
            break;
        }
        hash.update(&buffer[..bytes]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_or_bad_backup_keeps_the_current_cli() {
        let root = std::env::temp_dir().join(format!("acemusic-update-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let installed = root.join("acemusic");
        fs::write(&installed, b"old executable").unwrap();
        let update = Transaction::begin(&installed).unwrap();
        assert!(Transaction::begin(&installed).is_err());
        let candidate = root.join("candidate");
        fs::write(&candidate, b"new executable").unwrap();
        update.install(&candidate).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"new executable");
        assert!(update.install(&root.join("missing")).is_err());
        // The valid bytes can be backed up, but promotion across directories
        // must fail. The rollback for the current executable must still work.
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let misplaced = other.join("candidate");
        fs::write(&misplaced, b"third executable").unwrap();
        assert!(update.install(&misplaced).is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"new executable");
        let backup = update.backup(&digest(&mut regular(&installed).unwrap()).unwrap());
        let verified = fs::read(&backup).unwrap();
        fs::write(&backup, b"broken").unwrap();
        assert!(update.rollback().is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"new executable");
        fs::write(&backup, verified).unwrap();
        update.rollback().unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"old executable");
        drop(update);
        fs::remove_dir_all(root).unwrap();
    }
}
