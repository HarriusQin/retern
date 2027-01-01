//! Private files only. Write, sync, publish, sync the parent before commit.
use super::*;
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;
pub struct Store(PathBuf);

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0; N];
    getrandom::fill(&mut buf).map_err(|_| anyhow::anyhow!("randomness"))?;
    Ok(buf)
}
fn owned(m: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no preconditions.
    m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0
}
fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
impl Store {
    pub fn load() -> Result<Self> {
        let home = if let Some(p) = crate::config::var_os("HOME") {
            // A trailing slash or "/." would make lstat follow the last
            // symlink. Normalize syntax only, without resolving links.
            Path::new(&p).components().collect::<PathBuf>()
        } else {
            let root = PathBuf::from(std::env::var_os("HOME").context("no HOME")?);
            ensure!(root.is_absolute(), "HOME must be absolute");
            let current = root.join(".retern");
            let legacy = root.join(".tern");
            // Never copy a rotating grant or fork a user's identity. Treat a
            // dangling symlink as present so the checks below fail closed.
            if !exists(&current)? && exists(&legacy)? && exists(&legacy.join("identity"))? {
                legacy
            } else {
                current
            }
        };
        ensure!(home.is_absolute(), "RETERN_HOME must be absolute");
        match fs::DirBuilder::new().mode(0o700).create(&home) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let m = fs::symlink_metadata(&home)?;
        ensure!(m.is_dir() && owned(&m), "unsafe ReTern directory");
        Ok(Self(home))
    }
    // Public material only. A missing or mismatched entry forces the full proof.
    fn peer_path(&self, peer: Pin) -> PathBuf {
        self.0.join(format!("peer-{peer}"))
    }
    pub fn cached(&self, peer: Pin) -> Option<Vec<u8>> {
        let b = self.read(&self.peer_path(peer)).ok()??;
        peer.matches(&b).then(|| b.to_vec())
    }
    pub fn remember(&self, peer: Pin, public: &[u8]) -> Result<()> {
        ensure!(peer.matches(public), "refusing unverified identity");
        if self.cached(peer).is_none() {
            self.write(&self.peer_path(peer), public, true)?;
        }
        Ok(())
    }
    pub fn alias(&self, name: &str) -> Result<PathBuf> {
        self.record(name)?;
        Ok(self.0.join(format!("host-{name}")))
    }
    pub fn record(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            (1..=40).contains(&name.len())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
            "invalid session name"
        );
        Ok(self.0.join(format!("session-{name}")))
    }
    pub fn read(&self, path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let f = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let m = f.metadata()?;
        ensure!(
            m.is_file() && owned(&m) && m.nlink() == 1,
            "unsafe ReTern file"
        );
        let mut b = Zeroizing::new(Vec::with_capacity(2049));
        f.take(2049).read_to_end(&mut b)?;
        ensure!(b.len() <= 2048, "oversized ReTern file");
        Ok(Some(b))
    }
    pub fn write(&self, dest: &Path, data: &[u8], replace: bool) -> Result<()> {
        // All writers take the same directory lock. A single rename cannot
        // strand a second hard link if the process dies after publication.
        let directory = File::open(&self.0)?;
        directory.lock()?;
        if !replace {
            match fs::symlink_metadata(dest) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
                Ok(_) => bail!("ReTern file already exists"),
            }
        }
        let tmp = self.0.join(format!(".tmp-{}", link::hex(&random::<16>()?)));
        let mut f = File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let publish = (|| -> Result<()> {
            f.write_all(data)?;
            f.sync_all()?;
            fs::rename(&tmp, dest)?;
            Ok(())
        })();
        let _ = fs::remove_file(tmp);
        publish?;
        directory.sync_all()?;
        Ok(())
    }
    pub fn identity(&self) -> Result<Identity> {
        let path = self.0.join("identity");
        if let Some(b) = self.read(&path)? {
            return Identity::load(&b);
        }
        let seed = Zeroizing::new(random::<64>()?);
        self.write(&path, &seed[..], false)?;
        Identity::load(&seed[..])
    }
}
