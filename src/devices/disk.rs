//! Private block images for disposable sessions and checkpoints.
use super::DISK_BYTES;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek},
    os::windows::fs::OpenOptionsExt,
};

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
