//! The build seed is immutable. Test files are private and deleted by
//! Windows on close, including if the hosting process terminates.
use crate::devices::DISK_BYTES;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

fn validate(file: &mut File) -> io::Result<()> {
    validate_disk(file, true)
}

pub(crate) fn validate_disk(file: &mut File, clean: bool) -> io::Result<()> {
    let mut sb = [0u8; 104];
    file.seek(SeekFrom::Start(1024))?;
    file.read_exact(&mut sb)?;
    let field = |offset| u32::from_le_bytes(sb[offset..offset + 4].try_into().unwrap());
    if file.metadata()?.len() != DISK_BYTES
        || sb[56..58] != [0x53, 0xef]
        || field(24) != 2
        || field(4) != (DISK_BYTES / 4096) as u32
        || field(92) & 4 != 0
        || field(96) & !2 != 0
        || field(100) & !7 != 0
    {
        return Err(io::Error::other(
            "incompatible disk, expected Misa 32 MiB ext2",
        ));
    }
    if clean && sb[58..60] != [1, 0] {
        return Err(io::Error::other(
            "unclean ext2 disk, back up and run e2fsck before retrying",
        ));
    }
    Ok(())
}

pub fn finish(file: &mut File) -> Result<(), String> {
    file.sync_all()
        .and_then(|_| validate(file))
        .map_err(|e| format!("disk shutdown: {e}"))
}

// Read the private image after clean shutdown, outside the session timer
// and before closing the exclusive delete-on-close handle.
pub fn snapshot(file: &mut File) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::with_capacity(DISK_BYTES as usize);
    file.rewind()
        .and_then(|()| file.read_to_end(&mut bytes))
        .map_err(|e| format!("reading private disk: {e}"))?;
    if bytes.len() != DISK_BYTES as usize {
        return Err("incomplete private disk image".into());
    }
    Ok(bytes)
}

fn open(seed: &Path, path: &Path, temporary: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).share_mode(0);
    if temporary {
        const DELETE_ON_CLOSE: u32 = 0x04000000;
        options.custom_flags(DELETE_ON_CLOSE);
    } else {
        match options.open(path) {
            Ok(mut file) => {
                validate(&mut file)?;
                return Ok(file);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut source = File::open(seed)
        .map_err(|e| io::Error::new(e.kind(), format!("seed {}: {e}", seed.display())))?;
    validate(&mut source)?;
    source.rewind()?;
    fs::create_dir_all(path.parent().unwrap())?;
    // CREATE_NEW never truncates another session's disk, even if two
    // instances both observed a missing file above.
    let mut file = options.create_new(true).open(path)?;
    io::copy(&mut source, &mut file)?;
    file.sync_all()?;
    validate(&mut file)?;
    Ok(file)
}

pub enum Platform {
    Rv32,
    Arm,
}

// Mounted ext2 state is valid only together with the matching CPU and RAM.
pub(crate) fn private() -> io::Result<File> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ID: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "misa-disk-{}-{}",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    );
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .create_new(true)
        .custom_flags(0x04000000)
        .open(std::env::temp_dir().join(name))
}

pub(crate) fn copy_source(live: &Path, seed: &Path) -> Result<File, String> {
    let copy = || -> io::Result<File> {
        let mut source = match OpenOptions::new().read(true).share_mode(0).open(live) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => File::open(seed)?,
            Err(e) => return Err(e),
        };
        validate(&mut source)?;
        source.rewind()?;
        let mut f = private()?;
        io::copy(&mut source, &mut f)?;
        f.sync_all()?;
        validate(&mut f)?;
        Ok(f)
    };
    copy().map_err(|e| {
        format!(
            "private disk (source {live:?}, seed {}): {e}",
            seed.display()
        )
    })
}

impl Platform {
    pub fn acquire(self, seed: &Path, dir: &Path, temporary: bool) -> Result<File, String> {
        let (live, build) = match self {
            Self::Rv32 => (".misa/rootfs.ext2", r".\linux\build.ps1"),
            Self::Arm => (".misa/arm/rootfs.ext2", r".\linux\build.ps1 -Arch arm"),
        };
        let path = if temporary {
            dir.join(format!("trial-{}.ext2", std::process::id()))
        } else {
            Path::new(live).to_owned()
        };
        open(seed, &path, temporary).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                format!("{}: {e}. Build the seed with {build}", path.display())
            } else {
                format!("{}: {e}", path.display())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn missing_arm_seed_reports_path_and_build_command() {
        let dir = std::env::temp_dir().join(format!("misa-missing-{}", std::process::id()));
        for name in ["rootfs.ext2", "benchmark.ext2"] {
            let seed = dir.join(name);
            let error = Platform::Arm.acquire(&seed, &dir, true).unwrap_err();
            assert!(error.contains(&seed.display().to_string()));
            assert!(error.contains(r".\linux\build.ps1 -Arch arm"));
        }
        assert!(!dir.exists());
    }

    #[test]
    fn exclusive_disks_preserve_writes_and_reject_unclean_images() {
        let dir = std::env::temp_dir().join(format!("misa-disk-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let seed = dir.join("seed");
        let live = dir.join("live");
        let trial = dir.join("trial");
        let mut file = File::create_new(&seed).unwrap();
        let mut sb = [0u8; 104];
        sb[4..8].copy_from_slice(&8192u32.to_le_bytes());
        sb[24] = 2;
        sb[56..60].copy_from_slice(&[0x53, 0xef, 1, 0]);
        file.seek(SeekFrom::Start(1024)).unwrap();
        file.write_all(&sb).unwrap();
        file.set_len(DISK_BYTES).unwrap();
        drop(file);
        fs::write(&live, [0; 2048]).unwrap();
        assert!(copy_source(&live, &seed).is_err());
        let err = open(&seed, &live, false).unwrap_err();
        assert!(err.to_string().contains("incompatible"));
        assert_eq!(fs::read(&live).unwrap(), [0; 2048]);
        fs::remove_file(&live).unwrap();
        let fallback = copy_source(&live, &seed).unwrap();
        assert!(!live.exists());
        drop(fallback);
        let mut first = open(&seed, &live, false).unwrap();
        assert!(copy_source(&live, &seed).is_err());
        assert!(open(&seed, &live, false).is_err());
        first.rewind().unwrap();
        first.write_all(b"persist").unwrap();
        finish(&mut first).unwrap();
        drop(first);
        let mut copy = open(&seed, &trial, true).unwrap();
        copy.rewind().unwrap();
        let mut buf = [0xff; 7];
        copy.read_exact(&mut buf).unwrap();
        assert_eq!(buf, [0; 7]);
        drop(copy);
        assert!(!trial.exists());
        fs::remove_file(&seed).unwrap();
        let mut branch = copy_source(&live, &seed).unwrap();
        branch.rewind().unwrap();
        branch.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"persist");
        branch.rewind().unwrap();
        branch.write_all(b"changed").unwrap();
        drop(branch);
        let mut second = open(&seed, &live, false).unwrap();
        second.rewind().unwrap();
        second.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"persist");
        second.seek(SeekFrom::Start(1024 + 58)).unwrap();
        second.write_all(&[0]).unwrap();
        assert!(finish(&mut second).is_err());
        drop(second);
        assert!(
            open(&seed, &live, false)
                .unwrap_err()
                .to_string()
                .contains("unclean")
        );
        assert_eq!(live.metadata().unwrap().len(), DISK_BYTES);
        fs::remove_file(live).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
