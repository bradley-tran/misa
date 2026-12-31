//! Short ARM programs using the real cached dispatcher, MMU and SP804.
//! Prime each loop before timing a single uninterrupted WHP run.
use super::*;
use crate::arm_system::{SVC, USR};

const DATA: u32 = 0x4000_0000;
const A: u32 = 0x1_0000;
const B: u32 = 0x1_4000;
const PAGES: u32 = 2048;
const PERIOD: u32 = 16;

fn put(m: &mut Machine<'_>, addr: u32, words: &[u32]) {
    let bytes = object::pod::bytes_of_slice(words);
    m.vm.ram()[addr as usize..][..bytes.len()].copy_from_slice(bytes);
}

fn warm(m: &mut Machine<'_>, blocks: u32) -> Result<(), String> {
    m.vm.context().left = blocks;
    loop {
        m.returns += 1;
        match m.vm.run()? {
            TRANSLATE => {
                let pc = m.vm.context().key;
                m.translate(pc as u32, BLOCK_WORDS)?;
            }
            ARM_EVENT if context(&mut m.vm).board.acks == 1 => {
                context(&mut m.vm).board.event = 0;
                m.vm.resume()?;
            }
            BUDGET => return Ok(()),
            port => return Err(format!("unexpected warm-up exit {port:#x}")),
        }
    }
}

pub(super) fn run(
    name: &'static str,
    variant: VariantConfig,
    quick: bool,
    check_ram: bool,
) -> Result<Measurement, String> {
    let mut m = machine(
        variant.backend,
        VARIANTS[1].plan(),
        &[],
        &[],
        CacheMode::Reuse,
        None,
        variant.policy,
    )?;
    // The instruction page and vectors are shared. DATA aliases different
    // RAM in the two address spaces. All probes use enabled client domains.
    for (ttbr, pa) in [(A, 0x80_0000), (B, 0x100_0000)] {
        put(&mut m, ttbr, &[0xc12]);
        put(&mut m, ttbr + (DATA >> 18), &[pa | 0xc12]);
        put(&mut m, pa, &[if ttbr == A { 1 } else { 2 }]);
    }
    let c = context(&mut m.vm);
    c.sys.cp.c1 |= 1;
    c.sys.cp.ttbr = A;
    c.sys.cp.domains = 1;
    c.sys.control = USR;
    c.cpu.r[1] = DATA;
    let repeats = if quick { 512 } else { 4096 };
    let (prime, blocks, operations) = match name {
        "svc" => {
            // User load, SVC #1, privileged load, count, return and loop.
            put(&mut m, ENTRY, &[0xe5912000, 0xef000001, 0xeafffffc]);
            put(&mut m, 8, &[0xe5913000, 0xe2800001, 0xe1b0f00e]);
            (12, 3 * repeats, repeats)
        }
        "irq" => {
            c.cpu.r[4] = board::TIMER;
            for (addr, value) in [
                (board::SCTL, 1 << 15),
                (board::TIMER, PERIOD),
                (board::TIMER + 8, 0xe2),
                (board::VIC + 16, board::TIMER_LINE),
            ] {
                c.board
                    .access(0, addr, 4, Some(value))
                    .ok_or("timer setup")?;
            }
            put(&mut m, A + 0x404, &[0x1010_0412]);
            // Interrupt the user load loop every PERIOD ticks. The handler
            // loads the same VA, counts, acknowledges SP804 and returns.
            put(&mut m, ENTRY, &[0xe5912000, 0xeafffffd]);
            put(
                &mut m,
                0x18,
                &[0xe5913000, 0xe2800001, 0xe584300c, 0xe25ef004],
            );
            (4 * PERIOD, PERIOD * repeats, repeats)
        }
        "ttbr" => {
            c.sys.control = SVC;
            c.cpu.r[4] = B;
            c.cpu.r[5] = A;
            // Read DATA under A and B, count two TTBR writes and repeat.
            put(
                &mut m,
                ENTRY,
                &[
                    0xe5912000, 0xee024f10, 0xe5913000, 0xe2800002, 0xee025f10, 0xeafffff9,
                ],
            );
            (12, 3 * repeats, 2 * repeats)
        }
        "sections" | "fragmented" => {
            c.sys.control = SVC;
            c.cpu.r[4] = DATA + PAGES * PAGE as u32;
            c.cpu.r[5] = DATA;
            for i in 0..8 {
                // Reverse each physical pair for the fallback control.
                let n = if name == "sections" { i } else { i ^ 1 };
                put(&mut m, A + (DATA >> 18) + i * 4, &[((8 + n) << 20) | 0xc12]);
            }
            for i in 0..PAGES {
                put(&mut m, 0x80_0000 + i * PAGE as u32, &[1]);
            }
            // TLBI, sum one word per page, reset the cursor, repeat.
            put(
                &mut m,
                ENTRY,
                &[
                    0xee081f17, 0xe5912000, 0xe0800002, 0xe2811a01, 0xe1510004, 0x1afffffa,
                    0xe1a01005, 0xeafffff7,
                ],
            );
            let passes = if quick { 2 } else { 16 };
            (PAGES + 2, (PAGES + 2) * passes, PAGES * passes)
        }
        _ => unreachable!(),
    };
    warm(&mut m, prime)?;
    let before = counters(&mut m, Counts::default());
    let c = context(&mut m.vm);
    let initial = c.cpu.r[0];
    c.exec.left = blocks;
    m.vm.resume()?;
    m.returns += 1;
    let start = Instant::now();
    let exit = m.vm.run()?;
    let ns = start.elapsed().as_nanos() as u64;
    let delta = difference(counters(&mut m, Counts::default()), before);
    let c = context(&mut m.vm);
    if exit != BUDGET
        || c.exec.key != u64::from(ENTRY)
        || c.board.exceptions != 0
        || c.cpu.r[0] != initial + operations
        || c.cpu.r[2] != 1
        || (name == "ttbr" && c.cpu.r[3] != 2)
        || (name == "irq" && (delta[5] != repeats as u64 || delta[6] != repeats as u64))
        || (name == "sections"
            && variant.policy == Policy::Large
            && delta[PEAK - 1] != u64::from(operations / 512))
        || (name == "fragmented" && delta[PEAK - 1] != 0)
        || (matches!(name, "svc" | "irq" | "ttbr")
            && variant.policy != Policy::Single
            && (delta[MAPPING] == 0
                || delta[MAPPING + 2]
                    != u64::from(if name == "ttbr" {
                        operations
                    } else {
                        operations * 2
                    })))
    {
        return Err(format!(
            "{name}: exit={exit:#x} PC={:#x} r0={} + {} expected, registers={:?}, counters={delta:?}",
            c.exec.key, initial, operations, c.cpu.r
        ));
    }
    let mut meter = Meter::default();
    meter.states.push((
        name,
        Snapshot::read(&mut m, Counts::default(), &Block::default()),
    ));
    meter.samples.push(Timing {
        phase: name,
        ns,
        delta,
        local: m.vm.cache.occupancy(),
    });
    if check_ram {
        meter.ram.push(m.vm.ram().to_vec());
    }
    Ok(Measurement {
        meter,
        serial: Vec::new(),
        operations,
    })
}
