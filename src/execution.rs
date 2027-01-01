//! x64 block ABI for pretranslated and demand-translated programs.
//! R15 addresses Execution followed by guest state, R14 is the dispatcher.
//! Pinning lasts from the entry stub through any number of cached blocks.
use crate::{
    abi::*,
    whp::{self, Vm},
};
use std::mem::offset_of;

/// The width of the canonical storage slot, independent of operand width.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Width {
    W32,
    W64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub offset: usize,
    pub width: Width,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Scratch {
    Ax = 0,
    Cx = 1,
}

// RBP, RDI, RSI, R12, R13, R9, R10, R11 survive dispatch and address checks.
// The last three are volatile in Win64 and must be saved around refill calls.
const HOSTS: [u8; 8] = [5, 7, 6, 12, 13, 9, 10, 11];

#[derive(Clone, PartialEq, Eq)]
struct Binding {
    field: Field,
    host: u8,
}

impl Binding {
    fn volatile(&self) -> bool {
        (9..=11).contains(&self.host)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Plan {
    legacy: bool,
    bindings: Vec<Binding>,
    runtime: Option<Services>,
}

/// Optional partition entry points supplied by a guest with its own MMU
/// and resumable exceptions. All addresses refer to the embedded image.
#[derive(Clone, PartialEq, Eq)]
pub struct Services {
    pub dispatch: u64,
    pub handler: u64,
    pub refill: u64,
    pub trap: u64,
    pub instruction: u64,
}

impl Plan {
    // Write the same width that the dispatcher immediately reads. A partial
    // store followed by a full-width lookup can stall store forwarding.
    pub fn key32(&self, code: &mut Code, key: u32) {
        if self.legacy {
            code.put32(offset_of!(Execution, key), key);
        } else {
            code.emit(&[0xb8]); // mov eax,key (zero-extend)
            code.imm(key);
            code.key_from_ax();
        }
    }

    pub fn new(legacy: bool, fields: &[Field]) -> Self {
        assert!(fields.len() <= HOSTS.len() && (!legacy || fields.is_empty()));
        let mut bindings: Vec<Binding> = Vec::new();
        for (&field, host) in fields.iter().zip(HOSTS) {
            let size = if field.width == Width::W64 { 8 } else { 4 };
            assert!(field.offset >= size_of::<Execution>() && field.offset.is_multiple_of(size));
            assert!(field.offset + size <= PAGE);
            for b in &bindings {
                let end = b.field.offset + if b.field.width == Width::W64 { 8 } else { 4 };
                assert!(field.offset >= end || field.offset + size <= b.field.offset);
            }
            bindings.push(Binding { field, host });
        }
        Self {
            legacy,
            bindings,
            runtime: None,
        }
    }

    pub fn with_services(mut self, services: Services) -> Self {
        assert!(!self.legacy);
        self.runtime = Some(services);
        self
    }

    pub fn managed(&self) -> bool {
        self.runtime.is_some()
    }

    // Unlike a refill, an architectural helper can change every binding.
    // Return through the entry contract even after a bank switch.
    fn helper(&self, code: &mut Code, address: u64) {
        self.sync(code, false, false);
        code.emit(&[0x48, 0xb8]); // movabs rax,address
        code.emit(&address.to_le_bytes());
        code.emit(&[0x48, 0x83, 0xec, 32, 0xff, 0xd0, 0x48, 0x83, 0xc4, 32]);
        self.sync(code, true, false);
    }

    pub fn instruction(&self, code: &mut Code, word: u32) {
        self.instruction_at(
            code,
            word,
            self.runtime.as_ref().unwrap().instruction,
            RESULT,
        );
    }

    // The helper commits the next key on success. A nonzero return
    // requests a trap or a guest-specific terminal condition.
    pub fn instruction_at(&self, code: &mut Code, word: u32, address: u64, stop: u8) {
        self.inline_instruction(code, word, address, stop);
        code.dispatch();
    }

    // A successful helper with no control-flow or fetch effects may also
    // resume directly at the next instruction in this translated block.
    pub fn inline_instruction(&self, code: &mut Code, word: u32, address: u64, stop: u8) {
        code.emit(&[0xb9]); // mov ecx,word
        code.imm(word);
        self.helper(code, address);
        code.emit(&[0x85, 0xc0]);
        let resume = code.jcc(4);
        if stop == TRAP {
            self.exception(code);
        } else {
            code.stop(stop);
        }
        code.patch(resume);
    }

    fn host(&self, field: Field) -> Option<u8> {
        self.bindings
            .iter()
            .find(|b| b.field == field)
            .map(|b| b.host)
    }

    pub fn volatile_count(&self) -> usize {
        self.bindings.iter().filter(|b| b.volatile()).count()
    }

    pub fn read(&self, code: &mut Code, dst: Scratch, src: Field) {
        if let Some(host) = self.host(src) {
            code.mov(dst as u8, host, src.width);
        } else {
            code.transfer(src, dst as u8, true);
        }
    }

    pub fn write(&self, code: &mut Code, dst: Field, src: Scratch) {
        if let Some(host) = self.host(dst) {
            code.mov(host, src as u8, dst.width);
        } else {
            code.transfer(dst, src as u8, false);
        }
    }

    fn sync(&self, code: &mut Code, load: bool, volatile_only: bool) {
        for b in &self.bindings {
            if !volatile_only || b.volatile() {
                code.transfer(b.field, b.host, load);
            }
        }
    }

    fn stubs(&self) -> (Code, Code) {
        let mut enter = Code::default();
        self.sync(&mut enter, true, false);
        enter.dispatch();
        let mut leave = Code::default();
        self.sync(&mut leave, false, false);
        leave.emit(&[0xee, 0x0f, 0x0b]); // out dx,al; ud2
        (enter, leave)
    }

    pub fn exception(&self, code: &mut Code) {
        if self.managed() {
            self.trap(code);
        } else {
            code.stop(TRAP);
        }
    }

    fn trap(&self, code: &mut Code) {
        if self.legacy {
            code.emit(&[0x41, 0xff, 0xe5]); // jmp r13
        } else {
            code.emit(&[0x41, 0xff, 0x67, offset_of!(Execution, trap) as u8]);
        }
    }

    // ECX holds a wrapped 32-bit address. Return RCX ready for a word
    // access. Read store operands only after this sequence. The shadow
    // handler preserves all live registers, even on a redirected fault.
    pub fn address32(&self, code: &mut Code, backend: Backend, store: bool) {
        self.aligned(code, 3);
        self.byte_address(code, backend, store);
    }

    pub fn aligned(&self, code: &mut Code, mask: u8) {
        code.emit(&[0xf6, 0xc1, mask]); // test cl,mask
        let aligned = code.jcc(4);
        code.fault(Scratch::Cx, ALIGN_FAULT);
        self.trap(code);
        code.patch(aligned);
    }

    pub fn byte_address(&self, code: &mut Code, backend: Backend, store: bool) {
        if backend.is_shadow() {
            return;
        }

        code.emit(&[0x89, 0xca, 0xc1, 0xea, 12]); // edx = vpn
        self.tlb_address(code, backend, store);
    }

    // RCX retains the full guest address. EDX holds the validated VPN.
    pub fn tlb_address(&self, code: &mut Code, backend: Backend, store: bool) {
        code.emit(&[0x89, 0xd0, 0x25]); // eax = index
        code.imm(backend.entries() as u32 - 1);
        code.emit(&[0xc1, 0xe0, 4, 0x48, 0x01, 0xd8]); // rax = rbx + index * 16
        let tag = if store {
            offset_of!(Entry, write)
        } else {
            offset_of!(Entry, read)
        };
        code.emit(&[0xff, 0xc2, 0x39, 0x50, tag as u8]); // inc edx; cmp [rax+tag],edx
        let miss = code.jcc(5);
        code.emit(&[0x48, 0x03, 0x48, offset_of!(Entry, bias) as u8]); // add rcx,[rax+bias]
        let done = code.jump();
        code.patch(miss);
        self.refill_address(code, store);
        code.patch(done);
    }

    // Also used directly for guest accesses that cannot use the current
    // privilege's cached mappings. The guest supplies the access flags in R8.
    pub fn refill_address(&self, code: &mut Code, store: bool) {
        self.sync(code, false, true);
        code.emit(&[0xba]); // mov edx,store
        code.imm(u32::from(store));
        code.emit(&[0x48, 0x83, 0xec, 32]); // Win64 home space
        if self.legacy {
            code.emit(&[0x41, 0xff, 0xd4]); // call r12
        } else {
            code.emit(&[0x41, 0xff, 0x57, offset_of!(Execution, refill) as u8]);
        }
        code.emit(&[0x48, 0x83, 0xc4, 32]);
        self.sync(code, true, true);
        code.emit(&[0x48, 0x85, 0xc0]); // test rax,rax
        let ok = code.jcc(5);
        self.trap(code);
        code.patch(ok);
        code.emit(&[0x48, 0x89, 0xc1]); // mov rcx,rax
    }
}

#[derive(Default)]
pub struct Code(Vec<u8>);

impl Code {
    // RAX holds the complete key (zero-extended for 32-bit targets).
    pub fn key_from_ax(&mut self) {
        self.emit(&[0x49, 0x89, 0x47, offset_of!(Execution, key) as u8]);
    }

    pub fn fault(&mut self, address: Scratch, kind: u32) {
        self.transfer(
            Field {
                offset: offset_of!(Execution, fault_va),
                width: Width::W32,
            },
            address as u8,
            false,
        );
        self.put32(offset_of!(Execution, fault_kind), kind);
    }

    pub fn emit(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
    pub fn imm(&mut self, n: u32) {
        self.emit(&n.to_le_bytes());
    }

    fn mov(&mut self, dst: u8, src: u8, width: Width) {
        let rex = 0x40 | (u8::from(width == Width::W64) << 3) | ((src >> 3) << 2) | (dst >> 3);
        if rex != 0x40 {
            self.emit(&[rex]);
        }
        self.emit(&[0x89, 0xc0 | (src & 7) << 3 | (dst & 7)]);
    }

    // mov reg,[r15+disp] or mov [r15+disp],reg
    fn transfer(&mut self, field: Field, reg: u8, load: bool) {
        let rex = 0x41 | (u8::from(field.width == Width::W64) << 3) | ((reg >> 3) << 2);
        let short = field.offset < 128;
        let mode = if short { 0x47 } else { 0x87 };
        self.emit(&[rex, if load { 0x8b } else { 0x89 }, mode | ((reg & 7) << 3)]);
        if short {
            self.emit(&[field.offset as u8]);
        } else {
            self.imm(field.offset.try_into().unwrap());
        }
    }

    pub fn put32(&mut self, offset: usize, n: u32) {
        if offset < 128 {
            self.emit(&[0x41, 0xc7, 0x47, offset as u8]);
        } else {
            self.emit(&[0x41, 0xc7, 0x87]);
            self.imm(offset.try_into().unwrap());
        }
        self.imm(n);
    }

    pub fn jcc(&mut self, cc: u8) -> usize {
        self.emit(&[0x0f, 0x80 | cc]);
        self.imm(0);
        self.0.len()
    }

    pub fn jump(&mut self) -> usize {
        self.emit(&[0xe9]);
        self.imm(0);
        self.0.len()
    }

    pub fn patch(&mut self, after: usize) {
        let delta = i32::try_from(self.0.len() - after).unwrap();
        self.0[after - 4..after].copy_from_slice(&delta.to_le_bytes());
    }

    pub fn dispatch(&mut self) {
        self.emit(&[0x41, 0xff, 0xe6]);
    } // jmp r14

    pub fn stop(&mut self, port: u8) {
        self.emit(&[0xba]);
        self.imm(port.into());
        self.emit(&[0x41, 0xff, 0x67, offset_of!(Execution, leave) as u8]); // jmp [r15+leave]
    }
}

// In-process only. The embedded image, context offsets and ArmDisk geometry
// are fixed by this binary. Plan equality also checks every runtime vector
// and the ordered guest field -> x64 register bindings.
#[derive(PartialEq, Eq)]
struct Contract {
    backend: Backend,
    ram_bytes: usize,
    plan: Plan,
}

pub(crate) struct Retained {
    contract: Contract,
    backing: whp::Frozen,
}

pub struct FlatVm {
    vm: Vm,
    contract: Option<Contract>,
    ram_bytes: usize,
    entry: u64,
    pub cache: whp::CodeCache,
    pub code_bytes: usize,
}

#[derive(Clone, Copy)]
enum Memory<'a> {
    Default,
    Mapped(&'a [u8; FLAT_PAGES]),
    Sv39,
}

impl FlatVm {
    pub(crate) fn partition_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }

    pub(crate) fn partition(&self) -> &Vm {
        &self.vm
    }

    pub fn new(backend: Backend, plan: &Plan, blocks: &[(u64, Code)]) -> Result<Self, String> {
        Self::start(
            backend,
            plan,
            blocks,
            Memory::Default,
            RAM_SIZE,
            CacheMode::Classic,
            None,
        )
    }

    pub fn managed(
        backend: Backend,
        plan: &Plan,
        ram_bytes: usize,
        cache: CacheMode,
        retained: Option<Retained>,
    ) -> Result<Self, String> {
        assert!(plan.managed());
        Self::start(
            backend,
            plan,
            &[],
            Memory::Default,
            ram_bytes,
            cache,
            retained,
        )
    }

    pub(crate) fn freeze(self) -> Result<Retained, String> {
        Ok(Retained {
            contract: self
                .contract
                .ok_or("only the ARM disk cache can be retained")?,
            backing: self.vm.freeze()?,
        })
    }

    pub fn mapped(
        backend: Backend,
        plan: &Plan,
        permissions: &[u8; FLAT_PAGES],
    ) -> Result<Self, String> {
        assert!(!plan.legacy);
        Self::start(
            backend,
            plan,
            &[],
            Memory::Mapped(permissions),
            RAM_SIZE,
            CacheMode::Classic,
            None,
        )
    }

    pub fn sv39(backend: Backend, plan: &Plan, ram_bytes: usize) -> Result<Self, String> {
        assert!(!plan.legacy);
        Self::start(
            backend,
            plan,
            &[],
            Memory::Sv39,
            ram_bytes,
            CacheMode::Classic,
            None,
        )
    }

    fn start(
        backend: Backend,
        plan: &Plan,
        blocks: &[(u64, Code)],
        memory: Memory<'_>,
        ram_bytes: usize,
        cache: CacheMode,
        retained: Option<Retained>,
    ) -> Result<Self, String> {
        let contract = (cache == CacheMode::ArmDisk).then(|| Contract {
            backend,
            ram_bytes,
            plan: plan.clone(),
        });
        let frozen = match retained {
            Some(r) if contract.as_ref() == Some(&r.contract) => Some(r.backing),
            Some(_) => return Err("incompatible retained translation cache".into()),
            None => None,
        };
        let mut vm = Vm::with_frozen(ram_bytes, cache, frozen)?;
        let v = whp::vectors();
        let (dispatch, handler, refill) = if let Some(runtime) = &plan.runtime {
            assert!(matches!(memory, Memory::Default | Memory::Sv39));
            (runtime.dispatch, runtime.handler, runtime.refill)
        } else if matches!(memory, Memory::Sv39) {
            (v.native_dispatch, v.rv64_fault, v.rv64_refill)
        } else if let Memory::Mapped(perms) = memory {
            vm.memory()[FLAT_PERMS..FLAT_PERMS + FLAT_PAGES].copy_from_slice(perms);
            (v.native_dispatch, v.mapped_fault, v.mapped_refill)
        } else if plan.legacy {
            (v.legacy_dispatch, v.legacy_fault, v.flat_refill)
        } else {
            (v.native_dispatch, v.native_fault, v.flat_refill)
        };
        if matches!(memory, Memory::Sv39) {
            vm.install_sv39(handler);
        } else {
            vm.install_x64(handler);
        }
        let mem = vm.memory();
        let (enter, leave) = plan.stubs();
        let mut next = CODE_CACHE;
        let mut append = |code: &Code| -> Result<u64, String> {
            let at = next;
            next += code.0.len();
            if next > SHADOW {
                return Err("flat program exceeds code cache".into());
            }
            mem[at..next].copy_from_slice(&code.0);
            Ok((HIGH + at) as u64)
        };
        // Put the first block at the same address for every register plan.
        let mut targets = Vec::new();
        for (key, code) in blocks {
            targets.push((*key, append(code)?));
        }
        let entry = append(&enter)?;
        let leave = append(&leave)?;
        let trap = if let Some(runtime) = &plan.runtime {
            let mut stub = Code::default();
            plan.helper(&mut stub, runtime.trap);
            stub.dispatch();
            append(&stub)?
        } else {
            v.exit_trap
        };
        for (key, target) in targets {
            if plan.legacy && (key > u32::MAX as u64 || key & 3 != 0) {
                return Err("legacy dispatcher requires word-aligned 32-bit PCs".into());
            }
            let slot = dispatch_slot(key);
            if mem[slot + 8..slot + 16] != [0; 8] {
                return Err("pretranslated dispatch collision".into());
            }
            whp::publish(mem, key, target);
        }
        vm.start(dispatch, trap, refill, 0)?;
        let cache = vm.code_cache(cache, next);
        let mut machine = Self {
            vm,
            contract,
            ram_bytes,
            entry,
            cache,
            code_bytes: next - CODE_CACHE,
        };
        *machine.context() = Execution {
            tlb_mask: backend.entries().saturating_sub(1) as u32,
            trap,
            refill,
            leave,
            ..Default::default()
        };
        Ok(machine)
    }

    pub fn install(
        &mut self,
        key: u64,
        code: &Code,
        snapshot: std::ops::Range<usize>,
    ) -> Result<(), String> {
        self.cache
            .install(self.vm.storage(), key, &code.0, snapshot)?;
        self.code_bytes += code.0.len();
        self.resume()
    }

    pub fn resume(&mut self) -> Result<(), String> {
        self.vm.redispatch(self.entry)
    }

    pub fn context(&mut self) -> &mut Execution {
        // SAFETY: the stopped VM owns a page-aligned, integer-only prefix.
        unsafe { &mut *self.vm.memory().as_mut_ptr().add(STATE).cast() }
    }

    #[cfg(test)]
    pub fn guest(&mut self) -> &mut [u8] {
        &mut self.context_page()[size_of::<Execution>()..]
    }

    pub fn context_page(&mut self) -> &mut [u8] {
        &mut self.vm.memory()[STATE..STATE + PAGE]
    }

    pub fn ram(&mut self) -> &mut [u8] {
        &mut self.vm.memory()[RAM..RAM + self.ram_bytes]
    }

    pub fn prepare(&mut self, key: u64, budget: u32) -> Result<(), String> {
        let ctx = self.context();
        ctx.key = key;
        ctx.left = budget;
        ctx.refills = 0;
        ctx.faults = 0;
        ctx.fault_kind = 0;
        ctx.fault_va = 0;
        self.resume()
    }

    pub fn run(&mut self) -> Result<u8, String> {
        self.vm.run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic]
    fn overlapping_bindings_are_rejected() {
        Plan::new(
            false,
            &[
                Field {
                    offset: 128,
                    width: Width::W64,
                },
                Field {
                    offset: 132,
                    width: Width::W32,
                },
            ],
        );
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn full_keys_and_wide_slots_survive_refills() {
        let _guard = crate::machine::WHP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let fields: [Field; 8] = std::array::from_fn(|i| Field {
            offset: 128 + 8 * i,
            width: Width::W64,
        });
        let key = 0x1234_5678_0000_1001u64;
        let value = 0x8899_aabb_ccdd_eeffu64;
        for backend in [Backend::Shadow, Backend::Tlb256] {
            for pins in [0, 8] {
                let plan = Plan::new(false, &fields[..pins]);
                let mut code = Code::default();
                plan.read(&mut code, Scratch::Ax, fields[0]);
                plan.write(&mut code, fields[7], Scratch::Ax);
                code.emit(&[0x31, 0xc9]); // xor ecx,ecx
                plan.address32(&mut code, backend, false);
                code.emit(&[0x8b, 0x01]); // mov eax,[rcx]
                plan.read(&mut code, Scratch::Ax, fields[7]);
                plan.write(&mut code, fields[1], Scratch::Ax);
                code.stop(BREAK);
                let mut vm = FlatVm::new(backend, &plan, &[(key, code)]).unwrap();
                for wrong in [key ^ 1, key ^ (1 << 32)] {
                    vm.prepare(wrong, 1).unwrap();
                    assert_eq!(vm.run().unwrap(), TRANSLATE);
                    assert_eq!(vm.context().left, 1);
                }
                let at = fields[0].offset - size_of::<Execution>();
                vm.guest()[at..at + 8].copy_from_slice(&value.to_le_bytes());
                vm.prepare(key, 1).unwrap();
                assert_eq!(vm.run().unwrap(), BREAK);
                assert_eq!(vm.context().refills, 1);
                assert_eq!(vm.guest()[at + 8..at + 16], value.to_le_bytes());
                assert_eq!(vm.guest()[at + 56..at + 64], value.to_le_bytes());
            }
        }
    }
}
