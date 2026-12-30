//! Track only the RAM GPA mapping. Host accesses bypass WHP entirely.
use super::*;
use crate::devices::DISK_BYTES;
use std::{ops::Range, sync::OnceLock};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

type Query = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u64, u64, *mut u64, u32) -> i32;

fn query() -> Result<Query, String> {
    static API: OnceLock<Option<Query>> = OnceLock::new();
    API.get_or_init(|| {
        let mut features = 0u64;
        let mut written = 0;
        // SAFETY: the feature word is an SDK UINT64. WHP is linked for the
        // process lifetime. Query matches the optional SDK entry point.
        unsafe {
            if WHvGetCapability(
                WHvCapabilityCodeFeatures,
                (&raw mut features).cast(),
                8,
                &mut written,
            ) != 0
                || written != 8
                || features & (1 << 3) == 0
            {
                return None;
            }
            let module = GetModuleHandleA(c"WinHvPlatform.dll".as_ptr().cast());
            if module.is_null() {
                return None;
            }
            let f = GetProcAddress(module, c"WHvQueryGpaRangeDirtyBitmap".as_ptr().cast())?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                Query,
            >(f))
        }
    })
    .ok_or_else(|| "WHP dirty-page tracking unavailable. Full shell checkpoints still work.".into())
}

pub fn require_tracking() -> Result<(), String> {
    query().map(|_| ())
}

#[derive(Default)]
pub struct Bitmap(pub Vec<u64>);

impl Bitmap {
    pub fn new(bytes: usize) -> Self {
        Self(vec![0; bytes.div_ceil(PAGE * 64)])
    }

    pub fn mark(&mut self, range: Range<usize>) {
        if self.0.is_empty() || range.is_empty() {
            return;
        }
        for i in range.start / PAGE..range.end.div_ceil(PAGE) {
            self.0[i / 64] |= 1 << (i % 64);
        }
    }

    pub fn count(&self) -> usize {
        self.0.iter().map(|w| w.count_ones() as usize).sum()
    }
}

#[derive(Default)]
pub struct Writes {
    pub ram: Bitmap,
    pub disk: Bitmap,
}

pub struct Epoch {
    pub vp: Bitmap,
    pub host: Writes,
}

impl Vm {
    pub fn ram_io(&mut self) -> (&mut [u8], &mut Writes) {
        (&mut self.main.bytes()[RAM..], &mut self.writes)
    }

    pub fn track(&mut self) -> Result<(), String> {
        query()?;
        let bytes = self.main.size - RAM;
        // SAFETY: replace only the page-aligned RAM subrange with the same
        // backing and permissions before first VP entry. Keep shadow pages out.
        unsafe {
            check(
                "WHvMapGpaRange(track RAM)",
                WHvMapGpaRange(
                    self.handle,
                    self.main.mem.add(RAM).cast(),
                    RAM as u64,
                    bytes as u64,
                    WHvMapGpaRangeFlagRead
                        | WHvMapGpaRangeFlagWrite
                        | WHvMapGpaRangeFlagTrackDirtyPages,
                ),
            )?;
        }
        self.writes = Writes {
            ram: Bitmap::new(bytes),
            disk: Bitmap::new(DISK_BYTES as usize),
        };
        self.bitmap(&mut [])
    }

    fn bitmap(&self, words: &mut [u64]) -> Result<(), String> {
        let buffer = if words.is_empty() {
            ptr::null_mut()
        } else {
            words.as_mut_ptr()
        };
        // SAFETY: VP stopped. The aligned result covers guest RAM exactly,
        // or a null pointer and zero size explicitly start a clean epoch.
        unsafe {
            check(
                "WHvQueryGpaRangeDirtyBitmap",
                query()?(
                    self.handle,
                    RAM as u64,
                    (self.main.size - RAM) as u64,
                    buffer,
                    size_of_val(words) as u32,
                ),
            )
        }
    }

    pub fn take_dirty(&mut self) -> Result<Epoch, String> {
        let mut vp = Bitmap::new(self.main.size - RAM);
        self.bitmap(&mut vp.0)?;
        self.bitmap(&mut [])?;
        let host = std::mem::replace(
            &mut self.writes,
            Writes {
                ram: Bitmap::new(self.main.size - RAM),
                disk: Bitmap::new(DISK_BYTES as usize),
            },
        );
        Ok(Epoch { vp, host })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_writes_cover_crossings_and_repeated_pages() {
        let mut b = Bitmap::new(65 * PAGE);
        b.mark(PAGE..PAGE);
        b.mark(64 * PAGE - 1..64 * PAGE + 1);
        b.mark(64 * PAGE..65 * PAGE);
        assert_eq!(b.0, [1 << 63, 1]);
        assert_eq!(b.count(), 2);
    }
}
