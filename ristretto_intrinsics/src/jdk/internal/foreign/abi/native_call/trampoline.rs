#![expect(
    unsafe_code,
    reason = "FFM native linker defines naked_asm! trampolines and emits W^X executable pages"
)]
#![cfg_attr(
    all(
        target_arch = "x86_64",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ),
    expect(
        clippy::inline_asm_x86_intel_syntax,
        reason = "Rust inline assembly uses Intel syntax by default"
    )
)]

#[cfg(all(
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
use super::DowncallFrame;
#[cfg(all(
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
use super::upcall::upcall_dispatch;

// ---------------------------------------------------------------------------
// Architecture-specific naked_asm! trampolines (crate-mangled, zero global symbol collisions)
// ---------------------------------------------------------------------------

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn downcall_trampoline(_frame: *mut DowncallFrame) {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-32]!",
        "str x19, [sp, #16]",
        "mov x29, sp",
        "mov x19, x0",
        "ldr x9, [x19, #16]",
        "cbz x9, 2f",
        "sub sp, sp, x9",
        "ldr x10, [x19, #8]",
        "mov x11, sp",
        "1:",
        "ldp x12, x13, [x10], #16",
        "stp x12, x13, [x11], #16",
        "subs x9, x9, #16",
        "b.ne 1b",
        "2:",
        "ldp q0, q1, [x19, #144]",
        "ldp q2, q3, [x19, #176]",
        "ldp q4, q5, [x19, #208]",
        "ldp q6, q7, [x19, #240]",
        "ldr x9, [x19, #0]",
        "ldp x0, x1, [x19, #32]",
        "ldp x2, x3, [x19, #48]",
        "ldp x4, x5, [x19, #64]",
        "ldp x6, x7, [x19, #80]",
        "ldr x8, [x19, #96]",
        "blr x9",
        "stp x0, x1, [x19, #112]",
        "stp x2, x3, [x19, #128]",
        "stp q0, q1, [x19, #272]",
        "stp q2, q3, [x19, #304]",
        "mov sp, x29",
        "ldr x19, [sp, #16]",
        "ldp x29, x30, [sp], #32",
        "ret",
    );
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn upcall_trampoline() {
    core::arch::naked_asm!(
        "mov x9, sp",
        "stp x29, x30, [sp, #-16]!",
        "mov x29, sp",
        "sub sp, sp, #320",
        "str x9, [sp, #0]",
        "stp x0, x1, [sp, #16]",
        "stp x2, x3, [sp, #32]",
        "stp x4, x5, [sp, #48]",
        "stp x6, x7, [sp, #64]",
        "str x8, [sp, #80]",
        "stp q0, q1, [sp, #128]",
        "stp q2, q3, [sp, #160]",
        "stp q4, q5, [sp, #192]",
        "stp q6, q7, [sp, #224]",
        "mov x0, x16",
        "mov x1, sp",
        "bl {dispatch}",
        "ldp x0, x1, [sp, #96]",
        "ldp x2, x3, [sp, #112]",
        "ldp q0, q1, [sp, #256]",
        "ldp q2, q3, [sp, #288]",
        "add sp, sp, #320",
        "ldp x29, x30, [sp], #16",
        "ret",
        dispatch = sym upcall_dispatch,
    );
}

#[cfg(all(target_arch = "x86_64", any(target_os = "macos", target_os = "linux")))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn downcall_trampoline(_frame: *mut DowncallFrame) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push r12",
        "mov rbx, rdi",
        "mov rcx, [rbx + 16]",
        "test rcx, rcx",
        "jz 2f",
        "sub rsp, rcx",
        "mov rsi, [rbx + 8]",
        "mov rdi, rsp",
        "shr rcx, 3",
        "cld",
        "rep movsq",
        "2:",
        "movdqa xmm0, [rbx + 144]",
        "movdqa xmm1, [rbx + 160]",
        "movdqa xmm2, [rbx + 176]",
        "movdqa xmm3, [rbx + 192]",
        "movdqa xmm4, [rbx + 208]",
        "movdqa xmm5, [rbx + 224]",
        "movdqa xmm6, [rbx + 240]",
        "movdqa xmm7, [rbx + 256]",
        "mov r11, [rbx + 0]",
        "mov rax, [rbx + 24]",
        "mov rdi, [rbx + 32]",
        "mov rsi, [rbx + 40]",
        "mov rdx, [rbx + 48]",
        "mov rcx, [rbx + 56]",
        "mov r8,  [rbx + 64]",
        "mov r9,  [rbx + 72]",
        "call r11",
        "mov [rbx + 112], rax",
        "mov [rbx + 120], rdx",
        "movdqa [rbx + 272], xmm0",
        "movdqa [rbx + 288], xmm1",
        "lea rsp, [rbp - 16]",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

#[cfg(all(target_arch = "x86_64", any(target_os = "macos", target_os = "linux")))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn upcall_trampoline() {
    core::arch::naked_asm!(
        "lea r11, [rsp + 8]",
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 320",
        "mov [rsp + 0], r11",
        "mov [rsp + 16], rdi",
        "mov [rsp + 24], rsi",
        "mov [rsp + 32], rdx",
        "mov [rsp + 40], rcx",
        "mov [rsp + 48], r8",
        "mov [rsp + 56], r9",
        "movdqa [rsp + 128], xmm0",
        "movdqa [rsp + 144], xmm1",
        "movdqa [rsp + 160], xmm2",
        "movdqa [rsp + 176], xmm3",
        "movdqa [rsp + 192], xmm4",
        "movdqa [rsp + 208], xmm5",
        "movdqa [rsp + 224], xmm6",
        "movdqa [rsp + 240], xmm7",
        "mov rdi, r10",
        "mov rsi, rsp",
        "call {dispatch}",
        "mov rax, [rsp + 96]",
        "mov rdx, [rsp + 104]",
        "movdqa xmm0, [rsp + 256]",
        "movdqa xmm1, [rsp + 272]",
        "add rsp, 320",
        "pop rbp",
        "ret",
        dispatch = sym upcall_dispatch,
    );
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn downcall_trampoline(_frame: *mut DowncallFrame) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push rsi",
        "push rdi",
        "push r12",
        "mov rbx, rcx",
        "mov rcx, [rbx + 16]",
        "cmp rcx, 32",
        "jae 1f",
        "mov rcx, 32",
        "1:",
        "sub rsp, rcx",
        "mov rax, [rbx + 16]",
        "test rax, rax",
        "jz 2f",
        "mov rsi, [rbx + 8]",
        "mov rdi, rsp",
        "mov rcx, rax",
        "shr rcx, 3",
        "cld",
        "rep movsq",
        "2:",
        "movdqa xmm0, [rbx + 144]",
        "movdqa xmm1, [rbx + 160]",
        "movdqa xmm2, [rbx + 176]",
        "movdqa xmm3, [rbx + 192]",
        "mov r11, [rbx + 0]",
        "mov rcx, [rbx + 32]",
        "mov rdx, [rbx + 40]",
        "mov r8,  [rbx + 48]",
        "mov r9,  [rbx + 56]",
        "call r11",
        "mov [rbx + 112], rax",
        "mov [rbx + 120], rdx",
        "movdqa [rbx + 272], xmm0",
        "movdqa [rbx + 288], xmm1",
        "lea rsp, [rbp - 32]",
        "pop r12",
        "pop rdi",
        "pop rsi",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn upcall_trampoline() {
    core::arch::naked_asm!(
        "lea r11, [rsp + 8]",
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 352",
        "mov [rsp + 32], r11",
        "mov [rsp + 48], rcx",
        "mov [rsp + 56], rdx",
        "mov [rsp + 64], r8",
        "mov [rsp + 72], r9",
        "movdqa [rsp + 160], xmm0",
        "movdqa [rsp + 176], xmm1",
        "movdqa [rsp + 192], xmm2",
        "movdqa [rsp + 208], xmm3",
        "mov rcx, r10",
        "lea rdx, [rsp + 32]",
        "call {dispatch}",
        "mov rax, [rsp + 128]",
        "mov rdx, [rsp + 136]",
        "movdqa xmm0, [rsp + 288]",
        "movdqa xmm1, [rsp + 304]",
        "add rsp, 352",
        "pop rbp",
        "ret",
        dispatch = sym upcall_dispatch,
    );
}

// ---------------------------------------------------------------------------
// W^X executable trampoline allocator
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
unsafe extern "C" {
    #[cfg(target_arch = "aarch64")]
    fn pthread_jit_write_protect_np(enabled: libc::c_int);
    fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
}

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn VirtualAlloc(
        lp_address: *mut core::ffi::c_void,
        dw_size: usize,
        fl_allocation_type: u32,
        fl_protect: u32,
    ) -> *mut core::ffi::c_void;
    fn VirtualProtect(
        lp_address: *mut core::ffi::c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
    fn VirtualFree(lp_address: *mut core::ffi::c_void, dw_size: usize, dw_free_type: u32) -> i32;
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
    fn FlushInstructionCache(
        h_process: *mut core::ffi::c_void,
        lp_base_address: *const core::ffi::c_void,
        dw_size: usize,
    ) -> i32;
}

/// Owned W^X executable page holding a single per-stub upcall trampoline.
pub(super) struct ExecutableTrampoline {
    ptr: *mut u8,
    size: usize,
}

// SAFETY: Executable code pages are immutable once made RX and are freed only on Drop.
unsafe impl Send for ExecutableTrampoline {}
// SAFETY: Executable code pages are immutable once made RX and are freed only on Drop.
unsafe impl Sync for ExecutableTrampoline {}

impl ExecutableTrampoline {
    pub(super) fn allocate(stub_id: u64) -> Option<Self> {
        let code = encode_trampoline_bytes(stub_id);
        if code.is_empty() {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            Self::allocate_macos(&code)
        }
        #[cfg(target_os = "linux")]
        {
            Self::allocate_linux(&code)
        }
        #[cfg(target_os = "windows")]
        {
            Self::allocate_windows(&code)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            None
        }
    }

    #[cfg(target_os = "macos")]
    fn allocate_macos(code: &[u8]) -> Option<Self> {
        const MAP_JIT: libc::c_int = 0x0800;
        let page_size = 16_384usize;
        // SAFETY: Requesting anonymous RWX+MAP_JIT memory on macOS (W^X enforced via
        // `pthread_jit_write_protect_np` on Apple Silicon).
        let mut mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page_size,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | MAP_JIT,
                -1,
                0,
            )
        };
        let used_map_jit = mapped != libc::MAP_FAILED;
        if !used_map_jit {
            // SAFETY: Fallback anonymous RW mapping when `MAP_JIT` is unavailable.
            mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    page_size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if mapped == libc::MAP_FAILED {
                return None;
            }
        }
        let ptr = mapped.cast::<u8>();
        #[cfg(target_arch = "aarch64")]
        if used_map_jit {
            // SAFETY: Per-thread W^X toggle to writable before emitting trampoline bytes.
            unsafe {
                pthread_jit_write_protect_np(0);
            }
        }
        // SAFETY: `ptr` points to a fresh anonymous page of `page_size >= code.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
        }
        #[cfg(target_arch = "aarch64")]
        if used_map_jit {
            // SAFETY: Restore per-thread W^X executable protection immediately after write.
            unsafe {
                pthread_jit_write_protect_np(1);
            }
        }
        if !used_map_jit {
            // SAFETY: Flipping the newly written page from RW to RX.
            let prot_res =
                unsafe { libc::mprotect(mapped, page_size, libc::PROT_READ | libc::PROT_EXEC) };
            if prot_res != 0 {
                // SAFETY: Releasing the failed anonymous mapping.
                unsafe {
                    libc::munmap(mapped, page_size);
                }
                return None;
            }
        }
        // SAFETY: Flush instruction cache for the newly emitted trampoline bytes.
        unsafe {
            sys_icache_invalidate(mapped, code.len());
        }
        Some(Self {
            ptr,
            size: page_size,
        })
    }

    #[cfg(target_os = "linux")]
    fn allocate_linux(code: &[u8]) -> Option<Self> {
        let page_size = 4096usize;
        // SAFETY: Requesting anonymous RW memory page.
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return None;
        }
        let ptr = mapped.cast::<u8>();
        // SAFETY: `ptr` points to a fresh anonymous page of `page_size >= code.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
        }
        // SAFETY: Transitioning page from RW to RX (W^X).
        let prot_res =
            unsafe { libc::mprotect(mapped, page_size, libc::PROT_READ | libc::PROT_EXEC) };
        if prot_res != 0 {
            // SAFETY: Releasing the failed anonymous mapping.
            unsafe {
                libc::munmap(mapped, page_size);
            }
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: Flush data and instruction caches for the newly written trampoline.
            unsafe {
                let mut addr = ptr.addr();
                let end = addr + code.len();
                while addr < end {
                    core::arch::asm!("dc cvau, {0}", in(reg) addr, options(nostack));
                    addr += 16;
                }
                core::arch::asm!("dsb ish", options(nostack));
                let mut addr = ptr.addr();
                while addr < end {
                    core::arch::asm!("ic ivau, {0}", in(reg) addr, options(nostack));
                    addr += 16;
                }
                core::arch::asm!("dsb ish", "isb", options(nostack));
            }
        }
        Some(Self {
            ptr,
            size: page_size,
        })
    }

    #[cfg(target_os = "windows")]
    fn allocate_windows(code: &[u8]) -> Option<Self> {
        const MEM_COMMIT_RESERVE: u32 = 0x3000;
        const PAGE_READWRITE: u32 = 0x04;
        const PAGE_EXECUTE_READ: u32 = 0x20;
        let page_size = 4096usize;
        // SAFETY: Requesting anonymous RW page from Win32.
        let mapped = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                page_size,
                MEM_COMMIT_RESERVE,
                PAGE_READWRITE,
            )
        };
        if mapped.is_null() {
            return None;
        }
        let ptr = mapped.cast::<u8>();
        // SAFETY: `ptr` is valid for `page_size >= code.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
        }
        let mut old_protect = 0u32;
        // SAFETY: Transitioning page from RW to RX (W^X).
        let prot_res =
            unsafe { VirtualProtect(mapped, page_size, PAGE_EXECUTE_READ, &raw mut old_protect) };
        if prot_res == 0 {
            const MEM_RELEASE: u32 = 0x8000;
            // SAFETY: Releasing the failed `VirtualAlloc` region.
            unsafe {
                VirtualFree(mapped, 0, MEM_RELEASE);
            }
            return None;
        }
        // SAFETY: Flush instruction cache for the trampoline.
        unsafe {
            FlushInstructionCache(GetCurrentProcess(), mapped, code.len());
        }
        Some(Self {
            ptr,
            size: page_size,
        })
    }

    #[expect(clippy::cast_possible_wrap, reason = "pointer address to Java long")]
    pub(super) fn address(&self) -> i64 {
        self.ptr.expose_provenance() as i64
    }
}

impl Drop for ExecutableTrampoline {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        // SAFETY: `self.ptr` and `self.size` came directly from `libc::mmap`.
        unsafe {
            libc::munmap(self.ptr.cast::<libc::c_void>(), self.size);
        }
        #[cfg(target_os = "windows")]
        {
            const MEM_RELEASE: u32 = 0x8000;
            // SAFETY: `self.ptr` came directly from `VirtualAlloc`.
            unsafe {
                VirtualFree(self.ptr.cast::<core::ffi::c_void>(), 0, MEM_RELEASE);
            }
        }
    }
}

fn encode_trampoline_bytes(stub_id: u64) -> Vec<u8> {
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    {
        let entry = (upcall_trampoline as *const ()).addr() as u64;
        let mut buf = Vec::with_capacity(32);
        // ldr x16, #16  (PC+16 -> stub_id)
        buf.extend_from_slice(&0x5800_0090u32.to_le_bytes());
        // ldr x17, #20  (PC+20 -> entry; instruction is at +4 so +4+20=+24)
        buf.extend_from_slice(&0x5800_00B1u32.to_le_bytes());
        // br x17
        buf.extend_from_slice(&0xD61F_0220u32.to_le_bytes());
        // brk #0
        buf.extend_from_slice(&0xD420_0000u32.to_le_bytes());
        buf.extend_from_slice(&stub_id.to_le_bytes());
        buf.extend_from_slice(&entry.to_le_bytes());
        buf
    }
    #[cfg(all(
        target_arch = "x86_64",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    {
        let entry = (upcall_trampoline as *const ()).addr() as u64;
        let mut buf = Vec::with_capacity(23);
        // movabs r10, stub_id
        buf.extend_from_slice(&[0x49, 0xBA]);
        buf.extend_from_slice(&stub_id.to_le_bytes());
        // movabs r11, entry
        buf.extend_from_slice(&[0x49, 0xBB]);
        buf.extend_from_slice(&entry.to_le_bytes());
        // jmp r11
        buf.extend_from_slice(&[0x41, 0xFF, 0xE3]);
        buf
    }
    #[cfg(not(all(
        any(target_arch = "aarch64", target_arch = "x86_64"),
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    )))]
    {
        let _ = stub_id;
        Vec::new()
    }
}
