//! Direct boot of the repo-built, uncompressed ARM926 Linux Image.
use super::*;
use crate::arm_system::board::{self, RAM_BYTES};
use crate::devices::{self, Console};
use crate::execution::Retained;
use crate::linux::{
    Comparison, Mode,
    checkpoint::{Guest, MachineState, State as Saved, Stop as GuestStop, Target},
    disk,
    session::{Sample, Session, Stage},
    whp_bench,
};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};
use vm_fdt::{FdtWriter, FdtWriterResult};

mod measure;
#[cfg(test)]
mod tests;

const ENTRY: u32 = 0x8000;
const DTB: u32 = RAM_BYTES - (2 << 20);
const TIMEOUT: Duration = Duration::from_secs(120);
const SESSION_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) fn device_tree(disk: bool) -> FdtWriterResult<Vec<u8>> {
    let mut f = FdtWriter::new()?;
    let root = f.begin_node("")?;
    f.property_string("model", "Misa ARM Versatile PB")?;
    f.property_string("compatible", "arm,versatile-pb")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    f.property_u32("interrupt-parent", 1)?;
    let chosen = f.begin_node("chosen")?;
    // Linux applies sysctls after driver initialization. Keep the boot
    // markers visible, then keep kernel notices off the shell's UART.
    let rootfs = if disk {
        "root=/dev/vda rootfstype=ext2 rw rootwait init=/init"
    } else {
        "rdinit=/ram-init"
    };
    f.property_string(
        "bootargs",
        &format!("earlycon=pl011,0x101f1000 console=ttyAMA0,115200 loglevel=8 sysctl.kernel.printk=5 {rootfs}"),
    )?;
    f.property_string("stdout-path", "/amba/serial@101f1000")?;
    f.end_node(chosen)?;
    let mem = f.begin_node("memory@0")?;
    f.property_string("device_type", "memory")?;
    f.property_array_u32("reg", &[0, RAM_BYTES])?;
    f.end_node(mem)?;
    let cpus = f.begin_node("cpus")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 0)?;
    let cpu = f.begin_node("cpu@0")?;
    f.property_string("device_type", "cpu")?;
    f.property_string("compatible", "arm,arm926ej-s")?;
    f.property_u32("reg", 0)?;
    f.end_node(cpu)?;
    f.end_node(cpus)?;
    for (id, hz) in [(2, 24_000_000), (3, board::TIMEBASE)] {
        let clock = f.begin_node(&format!("clock-{hz}"))?;
        f.property_string("compatible", "fixed-clock")?;
        f.property_u32("#clock-cells", 0)?;
        f.property_u32("clock-frequency", hz)?;
        f.property_phandle(id)?;
        f.end_node(clock)?;
    }
    let module = f.begin_node("core-module@10000000")?;
    f.property_string_list(
        "compatible",
        vec!["arm,core-module-versatile".into(), "syscon".into()],
    )?;
    f.property_phandle(4)?;
    f.property_array_u32("reg", &[board::SYS, 0x200])?;
    f.end_node(module)?;
    // Misa extension. The stock syscon-poweroff driver performs a
    // read-modify-write after the kernel has shut down its devices.
    let poweroff = f.begin_node("poweroff")?;
    f.property_string("compatible", "syscon-poweroff")?;
    f.property_u32("regmap", 4)?;
    f.property_u32("offset", board::POWEROFF)?;
    f.property_u32("mask", 1)?;
    f.property_u32("value", 1)?;
    f.end_node(poweroff)?;
    let bus = f.begin_node("amba")?;
    f.property_string("compatible", "simple-bus")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    f.property_null("ranges")?;
    let vic = f.begin_node("interrupt-controller@10140000")?;
    f.property_string("compatible", "arm,versatile-vic")?;
    f.property_array_u32("reg", &[board::VIC, 4096])?;
    f.property_null("interrupt-controller")?;
    f.property_u32("#interrupt-cells", 1)?;
    f.property_u32("valid-mask", u32::MAX)?;
    f.property_phandle(1)?;
    f.end_node(vic)?;
    let sctl = f.begin_node("sctl@101e0000")?;
    f.property_string("compatible", "arm,primecell")?;
    f.property_array_u32("reg", &[board::SCTL, 4096])?;
    f.property_u32("clocks", 2)?;
    f.property_string("clock-names", "apb_pclk")?;
    f.end_node(sctl)?;
    let timer = f.begin_node("timer@101e2000")?;
    f.property_string_list(
        "compatible",
        vec!["arm,sp804".into(), "arm,primecell".into()],
    )?;
    f.property_array_u32("reg", &[board::TIMER, 4096])?;
    f.property_u32("interrupts", 4)?;
    f.property_array_u32("clocks", &[3, 3, 2])?;
    f.property_string_list(
        "clock-names",
        vec!["timer0".into(), "timer1".into(), "apb_pclk".into()],
    )?;
    f.end_node(timer)?;
    let uart = f.begin_node("serial@101f1000")?;
    f.property_string_list(
        "compatible",
        vec!["arm,pl011".into(), "arm,primecell".into()],
    )?;
    f.property_array_u32("reg", &[board::UART, 4096])?;
    f.property_u32("interrupts", 12)?;
    f.property_array_u32("clocks", &[2, 2])?;
    f.property_string_list("clock-names", vec!["uartclk".into(), "apb_pclk".into()])?;
    f.end_node(uart)?;
    f.end_node(bus)?;
    if disk {
        let block = f.begin_node(&format!("virtio@{VIRTIO:x}"))?;
        f.property_string("compatible", "virtio,mmio")?;
        f.property_array_u32("reg", &[VIRTIO, PAGE as u32])?;
        f.property_u32("interrupts", board::BLOCK_IRQ)?;
        f.property_null("dma-coherent")?;
        f.end_node(block)?;
    }
    f.end_node(root)?;
    f.finish()
}

pub(crate) fn validate(kernel: &[u8]) -> Result<(), String> {
    // Raw ARM Images have no universal header. Check the pinned kernel's
    // SVC entry and MIDR read to reject zImage, ELF and RV32 inputs.
    if !(PAGE..=(DTB - ENTRY) as usize).contains(&kernel.len())
        || kernel[..4] != 0xe321_f0d3u32.to_le_bytes()
        || kernel[4..8] != 0xee10_9f10u32.to_le_bytes()
    {
        return Err("expected a raw little-endian Versatile/PB ARM Linux Image".into());
    }
    Ok(())
}

fn machine(
    backend: Backend,
    plan: Plan,
    kernel: &[u8],
    dtb: &[u8],
    cache: CacheMode,
    retained: Option<Retained>,
    paging: Policy,
) -> Result<Machine<'static>, String> {
    let plan = Machine::services(plan, Some(cache));
    let warm = retained.is_some();
    let mut vm = FlatVm::managed(backend, &plan, RAM_BYTES as usize, cache, retained)?;
    vm.ram()[ENTRY as usize..][..kernel.len()].copy_from_slice(kernel);
    vm.ram()[DTB as usize..][..dtb.len()].copy_from_slice(dtb);
    let ctx = context(&mut vm);
    ctx.has_retained = u32::from(warm);
    ctx.sys = System::initial();
    ctx.cpu.r[1] = u32::MAX;
    ctx.cpu.r[2] = DTB;
    ctx.board.start();
    vm.prepare(ENTRY.into(), BLOCK_LIMIT)?;
    let mut m = Machine {
        vm,
        image: None,
        backend,
        plan,
        translations: 0,
        returns: 0,
    };
    m.paging(paging);
    Ok(m)
}

#[derive(Default)]
struct Output<'a> {
    target: Target,
    serial: Vec<u8>,
    banner: bool,
    clocksource: bool,
    session: Session,
    console: Console,
    meter: measure::Meter,
    retained: Option<Retained>,
    disk: Option<&'a mut fs::File>,
    block: devices::Block,
    counts: devices::Counts,
}

impl Output<'_> {
    fn complete_block(&mut self, vm: &mut FlatVm) -> Result<(), String> {
        let b = &context(vm).board;
        let reg = b.last_pa - VIRTIO;
        let write = (b.block_store != 0).then_some(b.data);
        self.counts.mmio += 1;
        let (ram, writes) = vm.partition_mut().ram_io();
        let value = self.block.access(
            reg,
            write,
            (0, ram),
            self.disk
                .as_deref_mut()
                .ok_or("virtio MMIO without ARM disk")?,
            &mut self.counts,
            writes,
        )?;
        let b = &mut context(vm).board;
        b.data = value;
        b.block_irq(self.block.irq);
        Ok(())
    }

    fn finish_disk(&mut self, board: &board::Board) -> Result<(), String> {
        if let Some(file) = &mut self.disk {
            disk::finish(file)?;
            if !self.session.clean {
                return Err("missing MISA root clean on ARM shutdown".into());
            }
            if self.counts.errors != 0 || self.counts.reads == 0 || board.block_interrupts == 0 {
                return Err(format!(
                    "ARM disk or interrupt checks failed: {:?}",
                    self.counts
                ));
            }
        }
        Ok(())
    }

    fn observe(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.serial.extend_from_slice(bytes);
        let text = String::from_utf8_lossy(&self.serial);
        self.banner |= text.contains("Linux version 6.12.123 ");
        self.clocksource |= text.contains("clocksource: arm,sp804:");
        if text
            .lines()
            .any(|line| line.starts_with("Kernel panic") || line.starts_with("Internal error:"))
        {
            return Err("ARM Linux kernel failure".into());
        }
        // A marker may span any number of serial buffer flushes.
        let n = self.serial.len().saturating_sub(64);
        self.serial.drain(..n);
        Ok(())
    }

    fn drain(&mut self, vm: &mut FlatVm, log: &mut fs::File, mode: Mode) -> Result<(), String> {
        let b = &mut context(vm).board;
        let bytes = &b.serial[..std::mem::take(&mut b.used) as usize];
        if !bytes.is_empty() {
            log.write_all(bytes).map_err(|e| e.to_string())?;
            if mode != Mode::Bench {
                let mut stdout = io::stdout().lock();
                stdout
                    .write_all(bytes)
                    .and_then(|_| stdout.flush())
                    .map_err(|e| e.to_string())?;
            }
            self.observe(bytes)?;
            if mode != Mode::Timer {
                self.console.output.clear();
                self.console.output.extend_from_slice(bytes);
                // Only the RAM comparison uses the shell smoke script.
                self.session.observe(
                    if mode == Mode::Bench && self.disk.is_none() {
                        Mode::Smoke
                    } else {
                        mode
                    },
                    &mut self.console,
                    Sample {
                        console: "ttyAMA0",
                        timebase: board::TIMEBASE,
                        ticks: b.ticks,
                        timer_irqs: b.interrupts,
                    },
                )?;
                if self.session.stage != Stage::Boot && b.acks == 0 {
                    return Err("init started before ARM timer interrupt".into());
                }
            }
        }
        Ok(())
    }
}

fn boot(
    m: &mut Machine<'_>,
    output: &mut Output,
    log: &mut fs::File,
    mode: Mode,
) -> Result<(), String> {
    let mut save = false;
    let mut terminal = (mode == Mode::Shell)
        .then(|| crate::terminal::Terminal::open("exit"))
        .transpose()?;
    let timeout = if mode == Mode::Timer {
        TIMEOUT
    } else {
        SESSION_TIMEOUT
    };
    context(&mut m.vm).board.session = u32::from(mode != Mode::Timer);
    context(&mut m.vm).board.disk = u32::from(output.disk.is_some());
    let start = Instant::now();
    let mut poll = start;
    if output.target == Target::Normal && mode == Mode::Bench {
        output.meter.start(m, output.counts, output.session.disk);
    }
    while output.session.stage == Stage::Interactive || start.elapsed() < timeout {
        if !save
            && let Some(input) = &mut terminal
            && poll.elapsed() >= Duration::from_millis(5)
        {
            save = input.poll(&mut output.console, output.target == Target::Shell(true))?;
            poll = Instant::now();
        }
        let board = &mut context(&mut m.vm).board;
        if board.input_ready() && !matches!(output.session.stage, Stage::Boot | Stage::Prompt) {
            board.more_input = u32::from(output.console.feed(|byte| board.receive(byte)));
        }
        let port = loop {
            m.returns += 1;
            let port = m.vm.run()?;
            if port != SYNC_MMIO {
                break port;
            }
            // The refill still owns the guest registers. Finish this access
            // and continue at the saved RIP without dispatch or a new tick.
            output.complete_block(&mut m.vm)?;
        };
        let ctx = context(&mut m.vm);
        if ctx.board.reboot != 0 && output.meter.compare_reboot {
            output.meter.reboot_requested();
        }
        let key = ctx.exec.key as u32;
        match port {
            TRANSLATE => {
                m.translate(key, BLOCK_WORDS)?;
                continue;
            }
            BUDGET => ctx.exec.left = BLOCK_LIMIT,
            ARM_EVENT => {}
            _ => return Err(format!("unexpected ARM Linux exit {port:#x}")),
        }
        output.drain(&mut m.vm, log, mode)?;
        if output.target == Target::Normal && mode == Mode::Bench {
            output
                .meter
                .observe(&output.session, m, output.counts, &output.block)?;
        }
        let board = &mut context(&mut m.vm).board;
        board.event = 0;
        if board.acks != 0 {
            if !output.banner || !output.clocksource || board.fetch_va == 0 || board.interrupts == 0
            {
                return Err("timer acknowledged before required ARM Linux milestones".into());
            }
            if mode == Mode::Timer {
                return Ok(());
            }
        }
        if board.reboot != 0 || board.poweroff != 0 {
            if matches!(mode, Mode::Smoke | Mode::Bench)
                && (board.uart_interrupts == 0 || board.rx_bytes == 0)
            {
                return Err("no ARM UART input interrupts".into());
            }
            if board.reboot != 0 {
                output.session.reboot()?;
            } else {
                output.session.shutdown()?;
            }
            if output.target == Target::Normal && mode == Mode::Bench {
                output
                    .meter
                    .finish(&output.session, m, output.counts, &output.block)?;
            }
            return Ok(());
        }
        m.vm.resume()?;
        if save || output.target.stop(&output.session) {
            return Ok(());
        }
    }
    Err(format!(
        "ARM Linux timed out after {timeout:?} at {:?}",
        output.session.stage
    ))
}

pub(crate) fn checkpoint_guest<'d>(
    backend: Backend,
    kernel: &[u8],
    disk: &'d mut fs::File,
    session: Session,
) -> Result<Box<dyn Guest + 'd>, String> {
    let dtb = device_tree(true).map_err(|e| e.to_string())?;
    let m = machine(
        backend,
        Plan::new(false, &[]),
        kernel,
        &dtb,
        CacheMode::ArmDisk,
        None,
        shadow::DEFAULT,
    )?;
    Ok(Box::new((
        m,
        Output {
            session,
            disk: Some(disk),
            ..Default::default()
        },
    )))
}

impl Guest for (Machine<'_>, Output<'_>) {
    fn parts(&mut self) -> (&mut crate::whp::Vm, &mut fs::File) {
        (
            self.0.vm.partition_mut(),
            self.1.disk.as_deref_mut().unwrap(),
        )
    }
    fn state(&mut self) -> Saved {
        let (m, o) = self;
        let c = context(&mut m.vm);
        let mut board = Box::new(c.board);
        debug_assert_eq!(board.used, 0);
        board.serial.fill(0);
        Saved::new(
            MachineState::Arm {
                key: c.exec.key,
                left: c.exec.left,
                cpu: c.cpu,
                sys: c.sys,
                board,
                block: o.block.clone(),
                counts: o.counts,
                serial: o.serial.clone(),
                banner: o.banner,
                clocksource: o.clocksource,
            },
            &o.session,
            &o.console,
        )
    }
    fn restore(&mut self, state: &Saved) {
        let MachineState::Arm {
            key,
            left,
            cpu,
            sys,
            board,
            block,
            counts,
            serial,
            banner,
            clocksource,
        } = &state.machine
        else {
            unreachable!()
        };
        let (m, o) = self;
        let c = context(&mut m.vm);
        c.exec.key = *key;
        c.exec.left = *left;
        c.cpu = *cpu;
        c.sys = *sys;
        c.board = **board;
        o.block = block.clone();
        o.counts = *counts;
        o.console = state.console.clone();
        o.session = state.session.clone();
        o.serial = serial.clone();
        o.banner = *banner;
        o.clocksource = *clocksource;
    }
    fn drive(&mut self, target: Target, log: &mut fs::File) -> Result<GuestStop, String> {
        let (m, o) = self;
        o.target = target;
        let mode = if matches!(target, Target::Shell(_)) {
            Mode::Shell
        } else {
            Mode::Bench
        };
        boot(m, o, log, mode)?;
        let b = &context(&mut m.vm).board;
        if b.reboot != 0 || b.poweroff != 0 {
            o.finish_disk(b)?;
        }
        Ok(if b.reboot != 0 {
            GuestStop::Reboot
        } else if b.poweroff != 0 {
            GuestStop::Shutdown
        } else {
            GuestStop::Paused
        })
    }
}

#[derive(Clone, Copy)]
enum Trial {
    Standard(whp_bench::Trial),
    Roots { policy: Policy, check_ram: bool },
    Cold,
    Warm,
}

impl From<CacheMode> for Trial {
    fn from(cache: CacheMode) -> Self {
        Self::Standard(cache.into())
    }
}

fn run_one(
    backend: Backend,
    kernel: &[u8],
    dtb: &[u8],
    mode: Mode,
    config: Trial,
    dir: &Path,
    output: &mut Output,
) -> Result<bool, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut log = fs::File::create(dir.join("serial.log")).map_err(|e| e.to_string())?;
    let mut info = fs::File::create(dir.join("status.txt")).map_err(|e| e.to_string())?;
    if mode == Mode::Bench && output.session.disk && !output.session.second {
        output.meter.start_session();
    }
    let cache = match config {
        Trial::Standard(c) => c.cache,
        Trial::Roots { .. } if !output.session.disk => CacheMode::Reuse,
        Trial::Roots { .. } => CacheMode::ArmDisk,
        Trial::Cold | Trial::Warm => CacheMode::ArmDisk,
    };
    let retain = matches!(config, Trial::Warm);
    if output.retained.is_some() != (retain && output.session.second) {
        return Err("unexpected ARM reboot cache state".into());
    }
    let mut m = match machine(
        backend,
        Plan::new(false, &[]),
        kernel,
        dtb,
        cache,
        output.retained.take(),
        match config {
            Trial::Roots { policy, .. } => policy,
            _ => shadow::DEFAULT,
        },
    ) {
        Ok(m) => m,
        Err(e) => {
            writeln!(info, "{e}").map_err(|err| err.to_string())?;
            return Err(e);
        }
    };
    if mode != Mode::Bench {
        println!("--- ARM {} (128 MiB, {cache:?}) ---", backend.name());
    }
    let result = boot(&mut m, output, &mut log, mode);
    let drained = output.drain(&mut m.vm, &mut log, mode);
    let result = result
        .and(drained)
        .and_then(|()| output.finish_disk(&context(&mut m.vm).board));
    if result.is_ok() && mode == Mode::Bench && output.session.second {
        output.meter.end_session(&mut m);
    }
    let (code_bytes, flushes) = (m.vm.code_bytes, m.vm.cache.flushes);
    let source_full = m.vm.cache.source_flushes;
    let code_full = flushes - source_full;
    let replacements = m.vm.cache.replacements;
    let ctx = context(&mut m.vm);
    let cp = ctx.sys.cp;
    let b = &ctx.board;
    let pc = ctx.exec.key & !1;
    let session = &output.session;
    let io = output.counts;
    let status = format!(
        "{}\nbanner={} fetch_va={:#010x} fetch_pa={:#010x}\n\
        pc={pc:#010x} cpsr={:#010x} c1={:#x} ttbr={:#010x} domains={:#x}\n\
        dfsr={:#x} ifsr={:#x} far={:#010x} exceptions={} first_fault={:#010x} kind={} word={:#010x}\n\
        undefined={} undefined_pc={:#010x} undefined_word={:#010x}\n\
        ticks={} deadline={} irq_tick={} timer_interrupts={} timer_acks={} interrupted_pc={:#010x} ack_pc={:#010x}\n\
        mode={mode:?} stage={:?} shell_pid={} child_pid={} sleep_ticks={} sleep_irqs={}\n\
        idle_ticks={} uart_interrupts={} rx_bytes={} poweroff={} reboot={}\n\
        disk={} root_clean={} block_interrupts={} block_mmio={} reads={} writes={} read_bytes={} written_bytes={} flush_requests={} io_errors={}\n\
        mmio={} last_pa={:#010x} refills={} faults={} blocks={} translations={} bytes={} flushes={} whp_returns={}\n\
        cache={cache:?} l2_probes={} l2_hits={} l2_source_mismatches={} l2_fetch_rejections={} replacements={replacements} code_full={code_full} source_full={source_full}\n",
        result.as_ref().err().map_or("PASS", String::as_str),
        output.banner,
        b.fetch_va,
        b.fetch_pa,
        ctx.status(),
        cp.c1,
        cp.ttbr,
        cp.domains,
        cp.dfsr,
        cp.ifsr,
        cp.far,
        b.exceptions,
        b.fault_pc,
        b.fault_kind,
        b.fault_word,
        b.undefined,
        b.undefined_pc,
        b.undefined_word,
        b.ticks,
        b.deadline,
        b.irq_tick,
        b.interrupts,
        b.acks,
        b.interrupted_pc,
        b.ack_pc,
        session.stage,
        session.shell.unwrap_or_default(),
        session.child.unwrap_or_default(),
        session.sleep_ticks,
        session.sleep_irqs,
        b.idle_ticks,
        b.uart_interrupts,
        b.rx_bytes,
        b.poweroff,
        b.reboot,
        session.disk,
        session.clean,
        b.block_interrupts,
        io.mmio,
        io.reads,
        io.writes,
        io.read_bytes,
        io.written_bytes,
        io.flushes,
        io.errors,
        b.mmio,
        b.last_pa,
        ctx.exec.refills,
        ctx.exec.faults,
        b.ticks - b.idle_ticks,
        m.translations,
        code_bytes,
        flushes,
        m.returns,
        ctx.reuse.probes,
        ctx.reuse.hits,
        ctx.reuse.changed,
        ctx.reuse.denied
    );
    info.write_all(status.as_bytes())
        .map_err(|e| e.to_string())?;
    if matches!(config, Trial::Roots { .. }) {
        writeln!(info, "paging={:?} {:?}", ctx.paging, ctx.mapping).map_err(|e| e.to_string())?;
    }
    if matches!(config, Trial::Cold | Trial::Warm) {
        let r = ctx.retained;
        writeln!(info, "retained={} retained_probes={} retained_hits={} retained_source_mismatches={} retained_fetch_rejections={}",
            ctx.has_retained, r.probes, r.hits, r.changed, r.denied).map_err(|e| e.to_string())?;
    }
    if result.is_ok() && mode != Mode::Bench {
        println!(
            "{}: ARM Linux {} ({})",
            backend.name(),
            if mode == Mode::Timer {
                format!("timer acknowledged at {:#010x}", b.ack_pc)
            } else if b.reboot != 0 {
                "reboot".into()
            } else {
                "shut down".into()
            },
            dir.display()
        );
    }
    result?;
    let reboot = b.reboot != 0;
    if reboot && retain {
        output.meter.frozen = Some(m.vm.cache.occupancy());
        output.retained = Some(m.vm.freeze()?);
    }
    Ok(reboot)
}

fn trial(
    backend: Backend,
    kernel: &[u8],
    dtb: &[u8],
    mode: Mode,
    dir: &Path,
    seed: Option<&Path>,
    config: Trial,
) -> Result<measure::Meter, String> {
    // Hold the exclusive handle across resets, including the gap between VPs.
    let mut file = seed
        .map(|path| disk::Platform::Arm.acquire(path, dir, mode != Mode::Shell))
        .transpose()?;
    let mut session = if mode == Mode::Bench && file.is_some() {
        Session::file_benchmark()
    } else {
        Session::first(file.is_some())
    };
    let mut meter = measure::Meter::default();
    match config {
        Trial::Standard(c) => meter.profile.sampling = c.sampling,
        Trial::Roots { check_ram, .. } => meter.check_ram = check_ram,
        Trial::Cold | Trial::Warm => meter.compare_reboot = true,
    }
    let mut retained = None;
    for i in 1.. {
        let boot_dir = if i == 1 {
            dir.to_owned()
        } else {
            dir.join(format!("boot-{i}"))
        };
        // Only the warm comparison can carry L2 across partition destruction.
        let mut output = Output {
            session,
            meter,
            retained,
            disk: file.as_mut(),
            ..Output::default()
        };
        if !run_one(backend, kernel, dtb, mode, config, &boot_dir, &mut output)? {
            if let Some(file) = output.disk {
                if matches!(config, Trial::Standard(_)) {
                    output.meter.profile.capture_disk(file)?;
                } else {
                    output.meter.disk = disk::snapshot(file)?;
                }
            }
            return Ok(output.meter);
        }
        session = output.session.next(mode);
        meter = output.meter;
        retained = output.retained;
    }
    unreachable!()
}

pub fn run(
    kernel: &[u8],
    selection: &[Backend],
    mode: Mode,
    quick: bool,
    seed: Option<&Path>,
    comparison: Option<Comparison>,
) -> Result<(), String> {
    validate(kernel)?;
    let dtb = device_tree(seed.is_some()).map_err(|e| format!("ARM device tree: {e}"))?;
    if dtb.len() > (RAM_BYTES - DTB) as usize {
        return Err("ARM device tree too large".into());
    }
    if mode == Mode::Bench {
        return measure::run(kernel, &dtb, quick, seed, comparison);
    }
    let cache = if seed.is_some() {
        CacheMode::ArmDisk
    } else {
        CacheMode::Reuse
    };
    let mut errors = vec![];
    for &backend in backends(selection)? {
        let dir = Path::new("target/misa-linux/arm").join(backend.name());
        if let Err(e) = trial(backend, kernel, &dtb, mode, &dir, seed, cache.into()) {
            errors.push(format!("{}: {e}", backend.name()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}
