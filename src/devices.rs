//! Byte queues and synchronous block I/O shared by the RISC-V and ARM boards.
use std::collections::VecDeque;

#[derive(Default, Clone, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Console {
    pub(super) input: VecDeque<u8>,
    pub output: Vec<u8>,
}

impl Console {
    pub fn enqueue(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > 4096 - self.input.len() {
            return Err("console input queue full".into());
        }
        self.input.extend(bytes);
        Ok(())
    }

    #[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
    pub fn feed(&mut self, mut accept: impl FnMut(u8) -> bool) -> bool {
        while let Some(&byte) = self.input.front() {
            if !accept(byte) {
                return true;
            }
            self.input.pop_front();
        }
        false
    }
}

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod block;
#[cfg(misa_host)]
pub(crate) mod disk;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub use block::{Block, DISK_BYTES};

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Counts {
    pub mmio: u64,
    pub reads: u64,
    pub writes: u64,
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub flushes: u64,
    pub errors: u64,
}

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
#[cfg(test)]
pub(crate) fn scratch() -> std::fs::File {
    use std::fs::File;
    use std::{
        os::windows::fs::OpenOptionsExt,
        sync::atomic::{AtomicUsize, Ordering},
    };
    static ID: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "misa-test-{}-{}",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    );
    File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(0x04000000) // FILE_FLAG_DELETE_ON_CLOSE
        .open(std::env::temp_dir().join(name))
        .unwrap()
}
