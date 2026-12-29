//! Direct boot of the repo-built, uncompressed ARM926 Linux Image.
use super::*;
use crate::arm_system::board::{self, RAM_BYTES};
use std::{
    fs,
    io::{self, Write},
    time::{Duration, Instant},
};
use vm_fdt::{FdtWriter, FdtWriterResult};

#[cfg(test)]
mod tests;

const ENTRY: u32 = 0x8000;
const DTB: u32 = RAM_BYTES - (2 << 20);
const TIMEOUT: Duration = Duration::from_secs(120);

fn device_tree() -> FdtWriterResult<Vec<u8>> {
    let mut f = FdtWriter::new()?;
    let root = f.begin_node("")?;
    f.property_string("model", "Misa ARM Versatile PB")?;
    f.property_string("compatible", "arm,versatile-pb")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    f.property_u32("interrupt-parent", 1)?;
    let chosen = f.begin_node("chosen")?;
    f.property_string(
        "bootargs",
        "earlycon=pl011,0x101f1000 console=ttyAMA0,115200 loglevel=8",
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
    f.property_string("compatible", "arm,core-module-versatile")?;
    f.property_array_u32("reg", &[board::SYS, 0x200])?;
    f.end_node(module)?;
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
    f.end_node(root)?;
    f.finish()
}

fn validate(kernel: &[u8]) -> Result<(), String> {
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
) -> Result<Machine<'static>, String> {
    let plan = Machine::services(plan, true);
    let mut vm = FlatVm::managed(backend, &plan, RAM_BYTES as usize)?;
    vm.ram()[ENTRY as usize..][..kernel.len()].copy_from_slice(kernel);
    vm.ram()[DTB as usize..][..dtb.len()].copy_from_slice(dtb);
    let ctx = context(&mut vm);
    ctx.sys = System::initial();
    ctx.cpu.r[1] = u32::MAX;
    ctx.cpu.r[2] = DTB;
    ctx.board.start();
    vm.prepare(ENTRY.into(), BLOCK_LIMIT)?;
    Ok(Machine {
        vm,
        image: None,
        backend,
        plan,
        translations: 0,
        returns: 0,
    })
}

#[derive(Default)]
struct Output {
    serial: Vec<u8>,
    banner: bool,
}

impl Output {
    fn observe(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.serial.extend_from_slice(bytes);
        let text = String::from_utf8_lossy(&self.serial);
        self.banner |= text.contains("Linux version 6.12.123 ");
        if text.contains("Kernel panic") || text.contains("Internal error:") {
            return Err("ARM Linux kernel failure".into());
        }
        // A marker may span any number of serial buffer flushes.
        let n = self.serial.len().saturating_sub(64);
        self.serial.drain(..n);
        Ok(())
    }

    fn drain(&mut self, vm: &mut FlatVm, log: &mut fs::File) -> Result<(), String> {
        let b = &mut context(vm).board;
        let bytes = &b.serial[..std::mem::take(&mut b.used) as usize];
        if !bytes.is_empty() {
            log.write_all(bytes).map_err(|e| e.to_string())?;
            io::stdout().write_all(bytes).map_err(|e| e.to_string())?;
            self.observe(bytes)?;
        }
        Ok(())
    }
}

fn boot(m: &mut Machine<'_>, output: &mut Output, log: &mut fs::File) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < TIMEOUT {
        m.returns += 1;
        let port = m.vm.run()?;
        let ctx = context(&mut m.vm);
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
        output.drain(&mut m.vm, log)?;
        let board = &context(&mut m.vm).board;
        if board.acks != 0 {
            if !output.banner || board.fetch_va == 0 || board.interrupts == 0 {
                return Err("timer acknowledged before required ARM Linux milestones".into());
            }
            return Ok(());
        }
        m.vm.resume()?;
    }
    Err(format!("ARM Linux timed out after {TIMEOUT:?}"))
}

fn run_one(backend: Backend, kernel: &[u8], dtb: &[u8]) -> Result<(), String> {
    let dir = std::path::Path::new("target/misa-linux/arm").join(backend.name());
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut log = fs::File::create(dir.join("serial.log")).map_err(|e| e.to_string())?;
    let mut info = fs::File::create(dir.join("status.txt")).map_err(|e| e.to_string())?;
    let mut m = match machine(backend, Plan::new(false, &[]), kernel, dtb) {
        Ok(m) => m,
        Err(e) => {
            writeln!(info, "{e}").map_err(|err| err.to_string())?;
            return Err(e);
        }
    };
    println!("--- ARM {} (128 MiB) ---", backend.name());
    let mut output = Output::default();
    let result = boot(&mut m, &mut output, &mut log);
    let drained = output.drain(&mut m.vm, &mut log);
    let result = result.and(drained);
    let (code_bytes, flushes) = (m.vm.code_bytes, m.vm.flushes);
    let ctx = context(&mut m.vm);
    let cp = ctx.sys.cp;
    let b = &ctx.board;
    let pc = ctx.exec.key & !1;
    let status = format!(
        "{}\nbanner={} fetch_va={:#010x} fetch_pa={:#010x}\n\
        pc={pc:#010x} cpsr={:#010x} c1={:#x} ttbr={:#010x} domains={:#x}\n\
        dfsr={:#x} ifsr={:#x} far={:#010x} exceptions={} first_fault={:#010x} kind={} word={:#010x}\n\
        ticks={} deadline={} irq_tick={} timer_interrupts={} timer_acks={} interrupted_pc={:#010x} ack_pc={:#010x}\n\
        mmio={} last_pa={:#010x} refills={} faults={} blocks={} translations={} bytes={} flushes={} whp_returns={}\n",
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
        b.ticks,
        b.deadline,
        b.irq_tick,
        b.interrupts,
        b.acks,
        b.interrupted_pc,
        b.ack_pc,
        b.mmio,
        b.last_pa,
        ctx.exec.refills,
        ctx.exec.faults,
        b.ticks,
        m.translations,
        code_bytes,
        flushes,
        m.returns
    );
    info.write_all(status.as_bytes())
        .map_err(|e| e.to_string())?;
    if result.is_ok() {
        println!(
            "{}: ARM Linux timer acknowledged at {:#010x} ({})",
            backend.name(),
            b.ack_pc,
            dir.display()
        );
    }
    result
}

pub fn run(kernel: &[u8], selection: &[Backend]) -> Result<(), String> {
    validate(kernel)?;
    let dtb = device_tree().map_err(|e| format!("ARM device tree: {e}"))?;
    if dtb.len() > (RAM_BYTES - DTB) as usize {
        return Err("ARM device tree too large".into());
    }
    let mut errors = vec![];
    for &backend in backends(selection)? {
        if let Err(e) = run_one(backend, kernel, &dtb) {
            errors.push(format!("{}: {e}", backend.name()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}
