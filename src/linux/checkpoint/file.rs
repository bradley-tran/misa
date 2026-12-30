//! v1 framing: magic, little-endian lengths, named machine fields, original
//! kernel, RAM, private disk and little-endian CRC32 over all preceding bytes.
use super::*;
use std::{
    io::Read,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

const MAGIC: &[u8; 8] = b"MISA\x01\r\n\0";
const HEADER: usize = 24;
const MAX_STATE: usize = 128 << 10;
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn check_destination(path: &Path) -> Result<(), String> {
    if path.try_exists().map_err(err)? {
        return Err(format!(
            "checkpoint destination already exists: {}",
            path.display()
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(err)?;
    }
    Ok(())
}

fn encode(f: &mut File, cfg: Config, kernel: &[u8], full: &Full) -> Result<(), String> {
    full.state.validate(cfg, kernel)?;
    let state = serde_json::to_vec(&(VERSION, cfg, &full.state)).map_err(|e| e.to_string())?;
    if state.len() > MAX_STATE
        || full.ram.len() != (cfg.mib as usize) << 20
        || full.disk.len() != DISK_BYTES as usize
    {
        return Err("invalid checkpoint size".into());
    }
    let mut header = [0; HEADER];
    header[..8].copy_from_slice(MAGIC);
    for (at, n) in header[8..].as_chunks_mut::<4>().0.iter_mut().zip([
        state.len(),
        kernel.len(),
        full.ram.len(),
        full.disk.len(),
    ]) {
        at.copy_from_slice(&(n as u32).to_le_bytes());
    }
    let mut crc = crc32fast::Hasher::new();
    for part in [header.as_slice(), &state, kernel, &full.ram, &full.disk] {
        crc.update(part);
        f.write_all(part).map_err(err)?;
    }
    f.write_all(&crc.finalize().to_le_bytes())
        .and_then(|_| f.sync_all())
        .map_err(err)
}

pub(super) fn write(path: &Path, cfg: Config, kernel: &[u8], full: &Full) -> Result<(), String> {
    check_destination(path)?;
    let tmp = path.with_file_name(format!(
        ".misa-{}-{}.tmp",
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
        .open(&tmp)
        .map_err(err)?;
    let result = encode(&mut f, cfg, kernel, full);
    drop(f);
    let result = result.and_then(|()| {
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(&tmp), wide(path));
        // SAFETY: terminated UTF-16 buffers remain live across the call.
        // No REPLACE_EXISTING, even if a competing writer won the race.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(super) fn read(path: &Path) -> Result<(Config, Vec<u8>, Full), String> {
    let mut f = File::options()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut header = [0; HEADER];
    f.read_exact(&mut header).map_err(err)?;
    if &header[..8] != MAGIC {
        return Err("unrecognized Misa checkpoint format".into());
    }
    let [len, k, r, d] = std::array::from_fn(|i| {
        u32::from_le_bytes(header[8 + i * 4..12 + i * 4].try_into().unwrap()) as usize
    });
    if len > MAX_STATE
        || k > 512 << 20
        || !(64 << 20..=512 << 20).contains(&r)
        || d != DISK_BYTES as usize
        || f.metadata().map_err(err)?.len() != (HEADER + len + k + r + d + 4) as u64
    {
        return Err("invalid checkpoint lengths".into());
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(&header);
    let mut part = |bytes| -> Result<Vec<u8>, String> {
        let mut buf = vec![0; bytes];
        f.read_exact(&mut buf).map_err(err)?;
        crc.update(&buf);
        Ok(buf)
    };
    let (version, cfg, state): (String, Config, State) = serde_json::from_slice(&part(len)?)
        .map_err(|e| format!("invalid checkpoint metadata: {e}"))?;
    if version != VERSION {
        return Err(format!(
            "checkpoint requires Misa {version}, running {VERSION}"
        ));
    }
    if r != (cfg.mib as usize) << 20 || k > r {
        return Err("invalid checkpoint memory configuration".into());
    }
    let kernel = part(k)?;
    state.validate(cfg, &kernel)?;
    let full = Full {
        state,
        ram: part(r)?,
        disk: part(d)?,
    };
    let mut check = [0; 4];
    f.read_exact(&mut check).map_err(err)?;
    if u32::from_le_bytes(check) != crc.finalize() {
        return Err("checkpoint CRC32 mismatch".into());
    }
    Ok((cfg, kernel, full))
}
