//! NetBSD's GPT/FFS image and the durable copy of a live session.
use crate::devices::{
    DISK_BYTES,
    disk::{private, snapshot},
};
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_READ, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

const ROOT: usize = 2048 * 512;
const SUPER: usize = ROOT + 8192;
const FFS: [u8; 16] = [
    0x5a, 0x8d, 0xf4, 0x49, 0x0e, 0xb1, 0xdc, 0x11, 0xb9, 0x9b, 0x00, 0x19, 0xd1, 0x87, 0x96, 0x48,
];

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

fn long(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

// image.sh builds one 30 MiB wedge starting at LBA 2048. Check both
// partition tables before trusting the fixed offset of its UFS1 superblock.
pub(super) fn validate(image: &[u8]) -> Result<(), String> {
    if image.len() != DISK_BYTES as usize {
        return Err("expected a 32 MiB NetBSD disk".into());
    }
    let entries = &image[1024..1024 + 16384];
    for (lba, other, table) in [(1, 65535, 2), (65535, 1, 65503)] {
        let mut h = [0; 92];
        h.copy_from_slice(&image[lba * 512..lba * 512 + 92]);
        let crc = word(&h, 16);
        h[16..20].fill(0);
        if &h[..8] != b"EFI PART"
            || word(&h, 12) != 92
            || crc32fast::hash(&h) != crc
            || long(&h, 24) != lba as u64
            || long(&h, 32) != other
            || long(&h, 72) != table as u64
            || word(&h, 80) != 128
            || word(&h, 84) != 128
            || word(&h, 88) != crc32fast::hash(entries)
            || &image[table * 512..table * 512 + entries.len()] != entries
        {
            return Err("invalid NetBSD GPT header or partition table".into());
        }
    }
    if entries[..16] != FFS
        || long(entries, 32) != 2048
        || long(entries, 40) != 63487
        || entries[128..].iter().any(|&b| b != 0)
    {
        return Err("expected a single 30 MiB NetBSD FFS partition on dk0".into());
    }
    // NetBSD sys/ufs/ffs/fs.h. FS_WASCLEAN (2) is a mounted filesystem.
    let sb = &image[SUPER..];
    if word(sb, 1372) != 0x011954
        || word(sb, 36) != 30720
        || word(sb, 48) != 8192
        || word(sb, 52) != 1024
    {
        return Err("incompatible NetBSD FFS superblock".into());
    }
    if sb[209] != 1 {
        return Err("unclean NetBSD FFS disk. Back up the image and check it with NetBSD fsck_ffs before retrying".into());
    }
    Ok(())
}

pub(super) fn seed(path: &Path) -> Result<File, String> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|e| format!("seed {}: {e}. Build with netbsd/build.ps1", path.display()))?;
    if file.metadata().map_err(|e| e.to_string())?.len() != DISK_BYTES {
        return Err("expected a 32 MiB NetBSD disk".into());
    }
    Ok(file)
}

pub(super) enum Source {
    Seed(File),
    Managed(Managed),
}

impl Source {
    pub(super) fn working_copy(&mut self) -> Result<File, String> {
        // Windows can deny replacement even with FILE_SHARE_DELETE. Close
        // the managed image before guest entry, keeping the session lock.
        let mut saved;
        let source = match self {
            Self::Seed(file) => file,
            Self::Managed(store) => {
                saved = File::options()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(&store.path)
                    .map_err(|e| format!("{}: {e}", store.path.display()))?;
                if saved.metadata().map_err(|e| e.to_string())?.len() != DISK_BYTES {
                    return Err(format!(
                        "{}: expected a 32 MiB NetBSD disk",
                        store.path.display()
                    ));
                }
                &mut saved
            }
        };
        let mut file = private().map_err(|e| e.to_string())?;
        source.rewind().map_err(|e| e.to_string())?;
        if io::copy(source, &mut file).map_err(|e| e.to_string())? != DISK_BYTES {
            return Err("disk changed during copy".into());
        }
        Ok(file)
    }
}

pub(super) struct Managed {
    // The lock must survive replacement of the image and every board.
    _lock: File,
    path: PathBuf,
}

impl Managed {
    pub(super) fn acquire(dir: &Path, source: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join("rootfs.lock"))
            .map_err(|e| format!("cannot lock NetBSD disk in {}: {e}", dir.display()))?;
        let disk = Self {
            _lock: lock,
            path: dir.join("rootfs.img"),
        };
        if let (Ok(a), Ok(b)) = (source.canonicalize(), disk.path.canonicalize())
            && a == b
        {
            return Err("the NetBSD seed cannot be the managed disk".into());
        }
        let error = |e| format!("{}: {e}", disk.path.display());
        if !disk.path.try_exists().map_err(error)? {
            let bytes = snapshot(&mut seed(source)?)?;
            validate(&bytes).map_err(|e| format!("{}: {e}", source.display()))?;
            disk.publish(&bytes, false).map_err(error)?;
        }
        Ok(disk)
    }

    pub(super) fn commit(&self, image: &[u8]) -> Result<(), String> {
        validate(image)?;
        self.publish(image, true)
            .map_err(|e| format!("saving {}: {e}", self.path.display()))
    }

    // Never truncate the last clean image. A failed or abandoned copy is
    // never used as a boot source, even after the host process is killed.
    fn publish(&self, image: &[u8], replace: bool) -> io::Result<()> {
        let tmp = self.path.with_file_name(format!(
            "rootfs-{}-{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut f = File::options()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&tmp)?;
        let result = f.write_all(image).and_then(|()| f.sync_all());
        drop(f);
        let result = result.and_then(|()| {
            let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
            let (from, to) = (wide(&tmp), wide(&self.path));
            let mut flags = MOVEFILE_WRITE_THROUGH;
            if replace {
                flags |= MOVEFILE_REPLACE_EXISTING;
            }
            // SAFETY: both paths are terminated UTF-16 buffers live through the call.
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal disk metadata, independent of the optional Docker artifacts.
    fn image() -> Vec<u8> {
        let mut disk = vec![0; DISK_BYTES as usize];
        let entries = &mut disk[1024..1024 + 16384];
        entries[..16].copy_from_slice(&FFS);
        entries[32..40].copy_from_slice(&2048u64.to_le_bytes());
        entries[40..48].copy_from_slice(&63487u64.to_le_bytes());
        let table_crc = crc32fast::hash(entries);
        disk.copy_within(1024..1024 + 16384, 65503 * 512);
        for (lba, other, table) in [(1usize, 65535u64, 2u64), (65535, 1, 65503)] {
            let h = &mut disk[lba * 512..lba * 512 + 92];
            h[..8].copy_from_slice(b"EFI PART");
            h[12..16].copy_from_slice(&92u32.to_le_bytes());
            h[24..32].copy_from_slice(&(lba as u64).to_le_bytes());
            h[32..40].copy_from_slice(&other.to_le_bytes());
            h[72..80].copy_from_slice(&table.to_le_bytes());
            h[80..84].copy_from_slice(&128u32.to_le_bytes());
            h[84..88].copy_from_slice(&128u32.to_le_bytes());
            h[88..92].copy_from_slice(&table_crc.to_le_bytes());
            let crc = crc32fast::hash(h);
            h[16..20].copy_from_slice(&crc.to_le_bytes());
        }
        for (offset, n) in [(36, 30720u32), (48, 8192), (52, 1024), (1372, 0x011954)] {
            disk[SUPER + offset..SUPER + offset + 4].copy_from_slice(&n.to_le_bytes());
        }
        disk[SUPER + 209] = 1;
        disk
    }

    #[test]
    fn require_both_gpt_copies_and_clean_ffs() {
        let mut bytes = image();
        validate(&bytes).unwrap();
        assert!(validate(&bytes[1..]).is_err());
        for i in [
            512,
            1024 + 32,
            65535 * 512 + 16,
            65503 * 512,
            SUPER + 1372,
            SUPER + 48,
        ] {
            bytes[i] ^= 1;
            assert!(validate(&bytes).is_err(), "offset {i}");
            bytes[i] ^= 1;
        }
        for clean in [0, 2, 3] {
            bytes[SUPER + 209] = clean;
            assert!(validate(&bytes).unwrap_err().contains("unclean"));
        }
    }

    #[test]
    fn exclusive_session_publishes_only_complete_clean_images() {
        let dir = std::env::temp_dir().join(format!("misa-netbsd-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let seed = dir.join("seed");
        let live = dir.join("rootfs.img");
        let mut bytes = image();
        fs::write(&seed, &bytes).unwrap();
        fs::write(&live, b"invalid").unwrap();
        let mut source = Source::Managed(Managed::acquire(&dir, &seed).unwrap());
        assert!(source.working_copy().is_err());
        assert_eq!(fs::read(&live).unwrap(), b"invalid");
        drop(source);
        fs::remove_file(&live).unwrap();
        let mut source = Source::Managed(Managed::acquire(&dir, &seed).unwrap());
        let mut working = source.working_copy().unwrap();
        assert!(Managed::acquire(&dir, &seed).is_err());
        let Source::Managed(store) = &source else {
            unreachable!()
        };
        working.rewind().unwrap();
        working.write_all(b"private").unwrap();
        drop(working);
        assert!(fs::read(&live).unwrap() == bytes);
        bytes[SUPER + 209] = 2;
        assert!(store.commit(&bytes).is_err());
        bytes[SUPER + 209] = 1;
        assert!(fs::read(&live).unwrap() == bytes);
        let blocked = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&live)
            .unwrap();
        bytes[ROOT + 40000] = 42;
        assert!(store.commit(&bytes).is_err());
        drop(blocked);
        assert_eq!(fs::read(&live).unwrap()[ROOT + 40000], 0);
        store.commit(&bytes).unwrap();
        assert!(Managed::acquire(&dir, &seed).is_err());
        assert_eq!(fs::read(&seed).unwrap()[ROOT + 40000], 0);
        drop(source);
        fs::remove_file(&seed).unwrap();
        assert!(Managed::acquire(&dir, &live).is_err());
        let mut reopened = Source::Managed(Managed::acquire(&dir, &seed).unwrap());
        assert!(snapshot(&mut reopened.working_copy().unwrap()).unwrap() == bytes);
        drop(reopened);
        fs::remove_file(live).unwrap();
        fs::remove_file(dir.join("rootfs.lock")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
