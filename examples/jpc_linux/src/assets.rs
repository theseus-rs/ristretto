//! Downloads, SHA-256 verifies, patches, compiles, and caches JPC + Tiny Core Linux 16.2
//! (Linux 6.12.11) into `~/.ristretto/jpc/`.

use crate::iso9660::{build_tinycore_iso, extract_file};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const JPC_ARCHIVE_URL: &str =
    "https://github.com/ianopolous/JPC/archive/58fd48803a4477e4f01a2f42d0346eace3c73b94.zip";
const JPC_ARCHIVE_SHA256: &str = "4bf575b7ed5b6f8ff5c6c21f511081730d345509628920794badd3457d6e63be";
const JPC_ARCHIVE_PREFIX: &str = "JPC-58fd48803a4477e4f01a2f42d0346eace3c73b94/";

const TINYCORE_ISO_URL: &str =
    "https://distro.ibiblio.org/tinycorelinux/16.x/x86/release/Core-16.2.iso";
const TINYCORE_ISO_SHA256: &str =
    "a80480b7e231490b2da00d1b54cee58c81fd5ebe509d31fb590dd7ccdae6baef";

const LAUNCHER_JAVA: &str =
    include_str!("../java/org/ristretto/jpc/RistrettoJpcLinuxLauncher.java");
const JPC_LINUX_PATCH_VERSION: &str = "linux612-v1";

const TINYCORE_ISOLINUX_CFG: &[u8] = concat!(
    "default microcore\n",
    "prompt 0\n",
    "timeout 1\n",
    "label microcore\n",
    "kernel /boot/vmlinuz\n",
    "initrd /boot/core.img\n",
    "append loglevel=6 base norestore noswap nodhcp nozswap nofstab nortc mitigations=off lpj=50000 noapic nolapic acpi=off noacpi nohz=off tsc=unstable\n",
)
.as_bytes();

/// Cached asset paths needed to boot modern Linux inside JPC.
#[derive(Debug)]
pub(crate) struct JpcLinuxAssets {
    pub(crate) jar_path: PathBuf,
    pub(crate) iso_path: PathBuf,
}

fn replace_once(src: &str, needle: &str, replacement: &str, label: &str) -> Result<String, String> {
    if !src.contains(needle) {
        return Err(format!("expected pattern not found while patching {label}"));
    }
    Ok(src.replacen(needle, replacement, 1))
}

fn replace_exact_count(
    src: &str,
    needle: &str,
    replacement: &str,
    expected: usize,
    label: &str,
) -> Result<String, String> {
    let count = src.matches(needle).count();
    if count != expected {
        return Err(format!(
            "expected {expected} occurrences while patching {label}, found {count}"
        ));
    }
    Ok(src.replace(needle, replacement))
}

/// Applies targeted x86 paging, TLB, `CMPXCHG8B`, and logging fixes to upstream JPC sources so
/// modern Linux 6.12 kernels boot reliably and quickly:
/// - `LinearAddressSpace.java`: enforce `CR0.WP` on supervisor read-only pages (`PDE.RW && PTE.RW`),
///   add TLB-safe `getQuadWord`/`setQuadWord` overrides, and insert only the requested 4 KiB page
///   for 4 MiB PSE superpages instead of wiping all 1024 TLB slots.
/// - `FastTLB.java`: flush on `CR0.WP` toggle, fix linear-address comparison bugs in
///   `flushNonGlobal()` and 4 MiB `invalidateTLBEntry()`, and upgrade to a 2-way set-associative
///   TLB so 4 MiB-strided kernel `rep movsb` copies never thrash.
/// - `ExecutableTables.java`: decode 32-bit `0F C7 /1` (`cmpxchg8b m64`) without requiring `REPNE`.
/// - `cmpxchg8b_M_mem.java`: route 64-bit loads/stores through `Pointer.get64`/`set64` so segment
///   prefixes (such as `fs:` for Linux per-CPU SLUB atomics) are honored.
/// - Silence high-frequency stdout debug prints (`FNSAVE_108`/`FRSTOR_108`, `START HALT`,
///   `CD DMA callback read`, `Decoded N blocks...`).
#[expect(clippy::too_many_lines)]
pub(crate) fn patch_jpc_linux_source(src_rel: &str, raw: Vec<u8>) -> Result<Vec<u8>, String> {
    match src_rel {
        "org/jpc/emulator/memory/LinearAddressSpace.java" => {
            let src =
                String::from_utf8(raw).map_err(|e| format!("LinearAddressSpace.java utf8: {e}"))?;
            // 1. Fix 4 KiB page R/W combination (always PDE.RW && PTE.RW for both user & supervisor).
            let src = replace_once(
                &src,
                "            boolean pageIsUser = tableUser && directoryUser;\n            boolean pageIsReadWrite = tableReadWrite || directoryReadWrite;\n            if (pageIsUser)\n                pageIsReadWrite = tableReadWrite && directoryReadWrite;",
                "            boolean pageIsUser = tableUser && directoryUser;\n            boolean pageIsReadWrite = tableReadWrite && directoryReadWrite;",
                "LinearAddressSpace.java 4KB CR0.WP",
            )?;
            // 2. Fix 4 MiB supervisor read-only write check to honor CR0.WP.
            let src = replace_once(
                &src,
                "                else\n                {\n                    if (isSupervisor)\n                        return PF_PROTECTION_VIOLATION_WS;\n                    else\n                        return PF_PROTECTION_VIOLATION_WU;\n                }",
                "                else\n                {\n                    if (isSupervisor)\n                    {\n                        if (writeProtectPages)\n                            return PF_PROTECTION_VIOLATION_WS;\n                    }\n                    else\n                        return PF_PROTECTION_VIOLATION_WU;\n                }",
                "LinearAddressSpace.java 4MB CR0.WP",
            )?;
            // 3. Insert only the requested 4 KiB page into FastTLB on 4 MiB PSE hits.
            let src = replace_once(
                &src,
                "            int mapAddress = 0xFFC00000 & offset;\n            for (int i=0; i<1024; i++,fourMegPageStartAddress += BLOCK_SIZE, mapAddress += BLOCK_SIZE)\n            {\n                Memory m = target.getReadMemoryBlockAt(fourMegPageStartAddress);\n                tlb.setPageSize(mapAddress, FOUR_M);\n                tlb.setReadMemoryBlockAt(isSupervisor, mapAddress, m);\n                if (directoryGlobal)\n                    continue;\n\n                tlb.addNonGlobalPage(mapAddress);\n            }\n\n            return tlb.getReadMemoryBlockAt(isSupervisor, offset);",
                "            int pageAddress = offset & ~0xFFF;\n            int physPageAddress = fourMegPageStartAddress | (offset & 0x3FF000);\n            Memory m = target.getReadMemoryBlockAt(physPageAddress);\n            tlb.setPageSize(pageAddress, FOUR_M);\n            tlb.setReadMemoryBlockAt(isSupervisor, pageAddress, m);\n            if (!directoryGlobal)\n                tlb.addNonGlobalPage(pageAddress);\n            return m;",
                "LinearAddressSpace.java 4MB read TLB insert",
            )?;
            let src = replace_once(
                &src,
                "            int mapAddress = 0xFFC00000 & offset;\n            for (int i=0; i<1024; i++, fourMegPageStartAddress += BLOCK_SIZE, mapAddress += BLOCK_SIZE)\n            {\n                Memory m = target.getWriteMemoryBlockAt(fourMegPageStartAddress);\n                tlb.setPageSize(mapAddress, FOUR_M);\n                tlb.setWriteMemoryBlockAt(isSupervisor, mapAddress, m);\n\n                if (directoryGlobal)\n                    continue;\n\n                tlb.addNonGlobalPage(mapAddress);\n            }\n            \n            return tlb.getWriteMemoryBlockAt(isSupervisor, offset);",
                "            int pageAddress = offset & ~0xFFF;\n            int physPageAddress = fourMegPageStartAddress | (offset & 0x3FF000);\n            Memory m = target.getWriteMemoryBlockAt(physPageAddress);\n            tlb.setPageSize(pageAddress, FOUR_M);\n            tlb.setWriteMemoryBlockAt(isSupervisor, pageAddress, m);\n            if (!directoryGlobal)\n                tlb.addNonGlobalPage(pageAddress);\n            return m;",
                "LinearAddressSpace.java 4MB write TLB insert",
            )?;
            // 4. Add TLB-miss-safe getQuadWord / setQuadWord overrides.
            let quadword_methods = concat!(
                "    public long getQuadWord(int offset)\n",
                "    {\n",
                "        try\n",
                "        {\n",
                "            return getReadMemoryBlockAt(offset).getQuadWord(offset & BLOCK_MASK);\n",
                "        }\n",
                "        catch (NullPointerException e)\n",
                "        {\n",
                "            Memory m = validateTLBEntryRead(offset);\n",
                "            try\n",
                "            {\n",
                "                return m.getQuadWord(offset & BLOCK_MASK);\n",
                "            }\n",
                "            catch (ArrayIndexOutOfBoundsException f)\n",
                "            {\n",
                "                return ((long) getDoubleWord(offset) & 0xFFFFFFFFL) | (((long) getDoubleWord(offset + 4)) << 32);\n",
                "            }\n",
                "        }\n",
                "        catch (ArrayIndexOutOfBoundsException e)\n",
                "        {\n",
                "            return ((long) getDoubleWord(offset) & 0xFFFFFFFFL) | (((long) getDoubleWord(offset + 4)) << 32);\n",
                "        }\n",
                "    }\n\n",
                "    public void setQuadWord(int offset, long data)\n",
                "    {\n",
                "        try\n",
                "        {\n",
                "            getWriteMemoryBlockAt(offset).setQuadWord(offset & BLOCK_MASK, data);\n",
                "        }\n",
                "        catch (NullPointerException e)\n",
                "        {\n",
                "            Memory m = validateTLBEntryWrite(offset);\n",
                "            try\n",
                "            {\n",
                "                m.setQuadWord(offset & BLOCK_MASK, data);\n",
                "            }\n",
                "            catch (ArrayIndexOutOfBoundsException f)\n",
                "            {\n",
                "                validateTLBEntryWrite(offset + 7);\n",
                "                setDoubleWord(offset, (int) data);\n",
                "                setDoubleWord(offset + 4, (int) (data >>> 32));\n",
                "            }\n",
                "        }\n",
                "        catch (ArrayIndexOutOfBoundsException e)\n",
                "        {\n",
                "            validateTLBEntryWrite(offset);\n",
                "            validateTLBEntryWrite(offset + 7);\n",
                "            setDoubleWord(offset, (int) data);\n",
                "            setDoubleWord(offset + 4, (int) (data >>> 32));\n",
                "        }\n",
                "    }\n\n",
                "    public void clear()\n",
                "    {\n",
                "        target.clear();\n",
                "    }",
            );
            let src = replace_once(
                &src,
                "    public void clear()\n    {\n        target.clear();\n    }",
                quadword_methods,
                "LinearAddressSpace.java quadword",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/memory/FastTLB.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("FastTLB.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "    private TLB_Entry[] cache = new TLB_Entry[TLB_SIZE];",
                "    private TLB_Entry[] cache = new TLB_Entry[TLB_SIZE];\n    private TLB_Entry[] cache2 = new TLB_Entry[TLB_SIZE];",
                "FastTLB.java cache2",
            )?;
            let src = replace_once(
                &src,
                "    @Override\n    public void setWriteProtectPages(boolean value) {\n\n    }",
                "    @Override\n    public void setWriteProtectPages(boolean value) {\n        flush();\n    }",
                "FastTLB.java setWriteProtectPages",
            )?;
            let src = replace_once(
                &src,
                "    @Override\n    public void flush() {\n        cache = new TLB_Entry[TLB_SIZE];\n    }",
                "    @Override\n    public void flush() {\n        cache = new TLB_Entry[TLB_SIZE];\n        cache2 = new TLB_Entry[TLB_SIZE];\n    }",
                "FastTLB.java flush",
            )?;
            let src = replace_once(
                &src,
                "                int page = value.intValue();\n                int index = TLBIndexOf(page << AddressSpace.INDEX_SHIFT);\n                if ((cache[index] == null) || (!cache[index].samePage(page)))\n                    continue;\n                cache[index] = null;\n                pageSize[index] = FOUR_K;",
                "                int page = value.intValue();\n                int linear = page << AddressSpace.INDEX_SHIFT;\n                int index = TLBIndexOf(linear);\n                if ((cache[index] != null) && cache[index].samePage(linear))\n                    cache[index] = null;\n                if ((cache2[index] != null) && cache2[index].samePage(linear))\n                    cache2[index] = null;\n                pageSize[page] = FOUR_K;",
                "FastTLB.java flushNonGlobal",
            )?;
            let two_way_accessors = concat!(
                "    @Override\n",
                "    public Memory getReadMemoryBlockAt(boolean isSupervisor, int addr) {\n",
                "        int index = TLBIndexOf(addr);\n",
                "        TLB_Entry entry = cache[index];\n",
                "        if ((entry != null) && entry.samePage(addr))\n",
                "            return entry.isRead(isSupervisor) ? entry.m : null;\n",
                "        entry = cache2[index];\n",
                "        if ((entry != null) && entry.samePage(addr))\n",
                "            return entry.isRead(isSupervisor) ? entry.m : null;\n",
                "        return null;\n",
                "    }\n\n",
                "    @Override\n",
                "    public void setReadMemoryBlockAt(boolean isSupervisor, int addr, Memory m) {\n",
                "        int index = TLBIndexOf(addr);\n",
                "        int bits = TLB_Entry.getAccess(isSupervisor, true, false, true);\n",
                "        if ((cache[index] != null) && cache[index].samePage(addr)) {\n",
                "            cache[index].m = m;\n",
                "            cache[index].accessBits |= bits;\n",
                "        } else if ((cache2[index] != null) && cache2[index].samePage(addr)) {\n",
                "            cache2[index].m = m;\n",
                "            cache2[index].accessBits |= bits;\n",
                "        } else {\n",
                "            cache2[index] = cache[index];\n",
                "            cache[index] = new TLB_Entry(m, addr & AddressSpace.INDEX_MASK, bits);\n",
                "        }\n",
                "    }\n\n",
                "    @Override\n",
                "    public Memory getWriteMemoryBlockAt(boolean isSupervisor, int addr) {\n",
                "        int index = TLBIndexOf(addr);\n",
                "        TLB_Entry entry = cache[index];\n",
                "        if ((entry != null) && entry.samePage(addr))\n",
                "            return entry.isWrite(isSupervisor) ? entry.m : null;\n",
                "        entry = cache2[index];\n",
                "        if ((entry != null) && entry.samePage(addr))\n",
                "            return entry.isWrite(isSupervisor) ? entry.m : null;\n",
                "        return null;\n",
                "    }\n\n",
                "    @Override\n",
                "    public void setWriteMemoryBlockAt(boolean isSupervisor, int addr, Memory m) {\n",
                "        int index = TLBIndexOf(addr);\n",
                "        int bits = TLB_Entry.getAccess(isSupervisor, false, true, false);\n",
                "        if ((cache[index] != null) && cache[index].samePage(addr)) {\n",
                "            cache[index].m = m;\n",
                "            cache[index].accessBits |= bits;\n",
                "        } else if ((cache2[index] != null) && cache2[index].samePage(addr)) {\n",
                "            cache2[index].m = m;\n",
                "            cache2[index].accessBits |= bits;\n",
                "        } else {\n",
                "            cache2[index] = cache[index];\n",
                "            cache[index] = new TLB_Entry(m, addr & AddressSpace.INDEX_MASK, bits);\n",
                "        }\n",
                "    }",
            );
            let old_accessors = concat!(
                "    @Override\n",
                "    public Memory getReadMemoryBlockAt(boolean isSupervisor, int addr) {\n",
                "        TLB_Entry entry = cache[TLBIndexOf(addr)];\n",
                "        if ((entry == null) || !entry.samePage(addr) || !entry.isRead(isSupervisor))\n",
                "            return null;\n",
                "        return  entry.m;\n",
                "    }\n\n",
                "    @Override\n",
                "    public void setReadMemoryBlockAt(boolean isSupervisor, int addr, Memory m) {\n",
                "        int index = TLBIndexOf(addr);\n",
                "        if ((cache[index] == null) || !cache[index].samePage(addr))\n",
                "            cache[index] = new TLB_Entry(m, addr & AddressSpace.INDEX_MASK, TLB_Entry.getAccess(isSupervisor, true, false, true));\n",
                "        else\n",
                "            cache[index].accessBits |= TLB_Entry.getAccess(isSupervisor, true, false, true);\n",
                "    }\n\n",
                "    @Override\n",
                "    public Memory getWriteMemoryBlockAt(boolean isSupervisor, int addr) {\n",
                "        TLB_Entry entry = cache[TLBIndexOf(addr)];\n",
                "        if ((entry == null) || !entry.samePage(addr) || !entry.isWrite(isSupervisor))\n",
                "            return null;\n",
                "        return  entry.m;\n",
                "    }\n\n",
                "    @Override\n",
                "    public void setWriteMemoryBlockAt(boolean isSupervisor, int addr, Memory m) {\n",
                "        int index = TLBIndexOf(addr);\n",
                "        if ((cache[index] == null) || !cache[index].samePage(addr))\n",
                "            cache[index] = new TLB_Entry(m, addr & AddressSpace.INDEX_MASK, TLB_Entry.getAccess(isSupervisor, false, true, false));\n",
                "        else\n",
                "            cache[index].accessBits |= TLB_Entry.getAccess(isSupervisor, false, true, false);\n",
                "    }",
            );
            let src = replace_once(&src, old_accessors, two_way_accessors, "FastTLB.java 2-way")?;
            let src = replace_once(
                &src,
                "            int page = TLBIndexOf(addr);\n            if ((cache[page] == null) || (!cache[page].samePage(addr)))\n                return;\n            cache[page] = null;",
                "            int page = TLBIndexOf(addr);\n            if ((cache[page] != null) && cache[page].samePage(addr))\n                cache[page] = null;\n            if ((cache2[page] != null) && cache2[page].samePage(addr))\n                cache2[page] = null;",
                "FastTLB.java invalidate 4KB",
            )?;
            let src = replace_once(
                &src,
                "                int page = TLBIndexOf(index << AddressSpace.INDEX_SHIFT);\n                if ((cache[page] == null) || (!cache[page].samePage(addr)))\n                    continue;\n                cache[page] = null;",
                "                int linear = index << AddressSpace.INDEX_SHIFT;\n                int page = TLBIndexOf(linear);\n                if ((cache[page] != null) && cache[page].samePage(linear))\n                    cache[page] = null;\n                if ((cache2[page] != null) && cache2[page].samePage(linear))\n                    cache2[page] = null;",
                "FastTLB.java invalidate 4MB",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/execution/decoder/ExecutableTables.java" => {
            let src =
                String::from_utf8(raw).map_err(|e| format!("ExecutableTables.java utf8: {e}"))?;
            let old = concat!(
                "        if (modrm < 0xC0)\n",
                "        {\n",
                "            switch (reg) {\n",
                "            case 0x00: return new org.jpc.emulator.execution.opcodes.pm.UnimplementedOpcode(blockStart, eip, prefices, input);\n",
                "            case 0x01:\n",
                "            case 0x02:\n",
                "            case 0x03:\n",
                "            case 0x04:\n",
                "            case 0x05:\n",
                "            case 0x06:\n",
                "            case 0x07: input.read8(); return new org.jpc.emulator.execution.opcodes.pm.InvalidOpcode(blockStart, eip, prefices, input);\n",
                "            }\n",
                "        }",
            );
            let new = concat!(
                "        if (modrm < 0xC0)\n",
                "        {\n",
                "            switch (reg) {\n",
                "            case 0x00: return new org.jpc.emulator.execution.opcodes.pm.UnimplementedOpcode(blockStart, eip, prefices, input);\n",
                "            case 0x01: return new org.jpc.emulator.execution.opcodes.pm.cmpxchg8b_M_mem(blockStart, eip, prefices, input);\n",
                "            case 0x02:\n",
                "            case 0x03:\n",
                "            case 0x04:\n",
                "            case 0x05:\n",
                "            case 0x06:\n",
                "            case 0x07: input.read8(); return new org.jpc.emulator.execution.opcodes.pm.InvalidOpcode(blockStart, eip, prefices, input);\n",
                "            }\n",
                "        }",
            );
            let src = replace_exact_count(&src, old, new, 2, "ExecutableTables.java cmpxchg8b")?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/execution/opcodes/pm/cmpxchg8b_M_mem.java" => {
            let src =
                String::from_utf8(raw).map_err(|e| format!("cmpxchg8b_M_mem.java utf8: {e}"))?;
            let old = concat!(
                "        long val2 = cpu.linearMemory.getQuadWord(op1.get(cpu));\n",
                "        if (val1 == val2)\n",
                "        {\n",
                "            cpu.zf(true);\n",
                "            long res = cpu.r_ecx.get32()& 0xffffffffL;\n",
                "            res = res << 32;\n",
                "            res |= (0xffffffffL & cpu.r_ebx.get32());\n",
                "            cpu.linearMemory.setQuadWord(op1.get(cpu), res);\n",
                "        }",
            );
            let new = concat!(
                "        long val2 = op1.get64(cpu);\n",
                "        if (val1 == val2)\n",
                "        {\n",
                "            cpu.zf(true);\n",
                "            long res = cpu.r_ecx.get32()& 0xffffffffL;\n",
                "            res = res << 32;\n",
                "            res |= (0xffffffffL & cpu.r_ebx.get32());\n",
                "            op1.set64(cpu, res);\n",
                "        }",
            );
            let src = replace_once(&src, old, new, "cmpxchg8b_M_mem.java segment base")?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/execution/opcodes/pm/fnsave_o32_M.java"
        | "org/jpc/emulator/execution/opcodes/pm/fnsave_o32_M_mem.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("{src_rel} utf8: {e}"))?;
            let src = replace_once(
                &src,
                "System.out.println(\"Warning: Using incomplete opcode: FNSAVE_108\");",
                "{}",
                src_rel,
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/execution/opcodes/pm/frstor_o32_M.java"
        | "org/jpc/emulator/execution/opcodes/pm/frstor_o32_M_mem.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("{src_rel} utf8: {e}"))?;
            let src = replace_once(
                &src,
                "System.out.println(\"Warning: Using incomplete opcode: FRSTOR_108\");",
                "{}",
                src_rel,
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/pci/peripheral/IDEChannel.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("IDEChannel.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "System.out.println(\"CD DMA callback read\");",
                "{}",
                "IDEChannel.java CD DMA print",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/execution/decoder/FastDecoder.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("FastDecoder.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "System.out.println(\"Decoded \"+decodeCount + \" blocks...\");",
                "{}",
                "FastDecoder.java decode print",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/processor/Processor.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("Processor.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "        System.out.printf(\"*****START HALT ticks=%016x\\n\", vmClock.getTicks());\n",
                "",
                "Processor.java START HALT print",
            )?;
            let src = replace_once(
                &src,
                "        System.out.printf(\"END HALT ticks=%016x, interrupts=%d\\n\", vmClock.getTicks(), ints);\n",
                "",
                "Processor.java END HALT print",
            )?;
            Ok(src.into_bytes())
        }
        _ => Ok(raw),
    }
}

/// Resolves the `~/.ristretto/jpc` cache directory.
pub(crate) fn cache_dir() -> Result<PathBuf, String> {
    if let Ok(override_dir) = std::env::var("RISTRETTO_JPC_CACHE_DIR")
        && !override_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(override_dir));
    }
    let home = dirs::home_dir().ok_or_else(|| "could not determine home directory".to_string())?;
    Ok(home.join(".ristretto").join("jpc"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn short_hash(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

async fn fetch_verified(
    cache_dir: &Path,
    filename: &str,
    url: &str,
    expected_sha256: &str,
) -> Result<PathBuf, String> {
    fs::create_dir_all(cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
    let path = cache_dir.join(filename);
    if path.is_file() {
        let bytes = fs::read(&path).map_err(|e| format!("read cached {filename}: {e}"))?;
        if sha256_hex(&bytes) == expected_sha256 {
            return Ok(path);
        }
    }

    #[expect(clippy::print_stderr, reason = "CLI download progress")]
    {
        eprintln!("Downloading {filename} from {url}...");
    }
    let client = reqwest::Client::builder()
        .user_agent("ristretto-jpc-linux-example/0.37")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download {url} failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "download {url} returned HTTP {}",
            response.status()
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("read response body for {url}: {e}"))?;
    let actual = sha256_hex(&bytes);
    if actual != expected_sha256 {
        return Err(format!(
            "SHA-256 mismatch for {filename}: expected {expected_sha256}, got {actual}"
        ));
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, &bytes).map_err(|e| format!("write {filename}: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("finalize {filename}: {e}"))?;
    Ok(path)
}

#[expect(clippy::print_stderr, reason = "CLI build progress")]
async fn ensure_tinycore_iso(dir: &Path) -> Result<PathBuf, String> {
    let iso_hash = short_hash(&[TINYCORE_ISO_SHA256.as_bytes(), TINYCORE_ISOLINUX_CFG]);
    let fast_iso_path = dir.join(format!("tinycore-16.2-{iso_hash}.iso"));
    if fast_iso_path.is_file() {
        return Ok(fast_iso_path);
    }

    let raw_iso_path =
        fetch_verified(dir, "Core-16.2.iso", TINYCORE_ISO_URL, TINYCORE_ISO_SHA256).await?;

    eprintln!(
        "Preparing Tiny Core Linux 16.2 (Linux 6.12.11) boot ISO with uncompressed initramfs..."
    );
    let raw_iso = fs::read(&raw_iso_path).map_err(|e| format!("read Core-16.2.iso: {e}"))?;
    let isolinux_bin = extract_file(&raw_iso, "boot/isolinux/isolinux.bin")?;
    let vmlinuz = extract_file(&raw_iso, "boot/vmlinuz")?;
    let core_gz = extract_file(&raw_iso, "boot/core.gz")?;

    let mut decoder = GzDecoder::new(Cursor::new(core_gz));
    let mut core_img = Vec::new();
    decoder
        .read_to_end(&mut core_img)
        .map_err(|e| format!("decompress boot/core.gz: {e}"))?;

    let fast_iso = build_tinycore_iso(&isolinux_bin, TINYCORE_ISOLINUX_CFG, &vmlinuz, &core_img)?;
    let tmp = fast_iso_path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, fast_iso).map_err(|e| format!("write fast Tiny Core ISO: {e}"))?;
    fs::rename(&tmp, &fast_iso_path).map_err(|e| format!("finalize fast Tiny Core ISO: {e}"))?;
    Ok(fast_iso_path)
}

/// Ensures the compiled `jpc-linux-<hash>.jar` and prepared Tiny Core Linux 16.2 ISO exist in
/// `~/.ristretto/jpc/` and returns their paths.
#[expect(clippy::too_many_lines, clippy::print_stderr)]
pub(crate) async fn ensure_jpc_linux_assets(java_home: &Path) -> Result<JpcLinuxAssets, String> {
    let dir = cache_dir()?;
    let iso_path = ensure_tinycore_iso(&dir).await?;

    let bundle_hash = short_hash(&[
        LAUNCHER_JAVA.as_bytes(),
        JPC_ARCHIVE_SHA256.as_bytes(),
        JPC_LINUX_PATCH_VERSION.as_bytes(),
    ]);
    let jar_path = dir.join(format!("jpc-linux-{bundle_hash}.jar"));
    if jar_path.is_file() {
        return Ok(JpcLinuxAssets { jar_path, iso_path });
    }

    let jpc_zip_path = fetch_verified(
        &dir,
        "jpc-58fd48803a44.zip",
        JPC_ARCHIVE_URL,
        JPC_ARCHIVE_SHA256,
    )
    .await?;

    eprintln!("Building JPC x86 Linux emulator JAR (cached for future runs)...");
    let work = dir.join(format!("build-linux-{}", std::process::id()));
    let src_dir = work.join("src");
    let classes_dir = work.join("classes");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&src_dir).map_err(|e| format!("create src dir: {e}"))?;
    fs::create_dir_all(&classes_dir).map_err(|e| format!("create classes dir: {e}"))?;

    let jpc_bytes = fs::read(&jpc_zip_path).map_err(|e| format!("read jpc zip: {e}"))?;
    let mut jpc_zip =
        ZipArchive::new(Cursor::new(jpc_bytes)).map_err(|e| format!("open jpc zip: {e}"))?;

    let mut java_sources: Vec<PathBuf> = Vec::new();
    let mut resources: Vec<(String, Vec<u8>)> = Vec::new();

    for i in 0..jpc_zip.len() {
        let mut entry = jpc_zip
            .by_index(i)
            .map_err(|e| format!("read zip entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| format!("read zip entry name {i}: {e}"))?
            .into_owned();
        let Some(rel) = name.strip_prefix(JPC_ARCHIVE_PREFIX) else {
            continue;
        };
        if let Some(src_rel) = rel.strip_prefix("src/")
            && Path::new(src_rel)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
            && !src_rel.starts_with("org/jpc/plugins/")
        {
            let dest = src_dir.join(src_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            let mut content = Vec::new();
            entry
                .read_to_end(&mut content)
                .map_err(|e| format!("extract {rel}: {e}"))?;
            let content = patch_jpc_linux_source(src_rel, content)?;
            fs::write(&dest, content).map_err(|e| format!("write {}: {e}", dest.display()))?;
            java_sources.push(dest);
        } else if rel == "resources/bios/bios.bin"
            || rel == "resources/bios/vgabios.bin"
            || rel == "resources/jpc.png"
        {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("extract {rel}: {e}"))?;
            resources.push((rel.to_string(), buf));
        }
    }

    let launcher_dest = src_dir.join("org/ristretto/jpc/RistrettoJpcLinuxLauncher.java");
    if let Some(parent) = launcher_dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir launcher dir: {e}"))?;
    }
    fs::write(&launcher_dest, LAUNCHER_JAVA).map_err(|e| format!("write launcher java: {e}"))?;
    java_sources.push(launcher_dest);

    let argfile = work.join("sources.txt");
    let mut arg_text = String::new();
    for path in &java_sources {
        arg_text.push('"');
        arg_text.push_str(&path.to_string_lossy().replace('\\', "/"));
        arg_text.push_str("\"\n");
    }
    fs::write(&argfile, arg_text).map_err(|e| format!("write javac argfile: {e}"))?;

    let javac = if cfg!(windows) {
        java_home.join("bin").join("javac.exe")
    } else {
        java_home.join("bin").join("javac")
    };
    let status = Command::new(&javac)
        .args(["--release", "8", "-nowarn", "-Xlint:none", "-d"])
        .arg(&classes_dir)
        .arg(format!("@{}", argfile.display()))
        .status()
        .map_err(|e| format!("failed to run {}: {e}", javac.display()))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&work);
        return Err(format!("javac failed compiling JPC with status {status}"));
    }

    let tmp_jar = jar_path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let file = fs::File::create(&tmp_jar).map_err(|e| format!("create jar: {e}"))?;
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        writer
            .start_file("META-INF/MANIFEST.MF", opts)
            .map_err(|e| format!("write manifest: {e}"))?;
        writer
            .write_all(
                b"Manifest-Version: 1.0\r\nMain-Class: org.ristretto.jpc.RistrettoJpcLinuxLauncher\r\n",
            )
            .map_err(|e| format!("write manifest body: {e}"))?;

        add_directory_to_jar(&mut writer, &classes_dir, &classes_dir, opts)?;
        for (name, data) in &resources {
            writer
                .start_file(name, opts)
                .map_err(|e| format!("write resource {name}: {e}"))?;
            writer
                .write_all(data)
                .map_err(|e| format!("write resource data {name}: {e}"))?;
        }
        writer.finish().map_err(|e| format!("finalize jar: {e}"))?;
    }
    let _ = fs::remove_dir_all(&work);
    fs::rename(&tmp_jar, &jar_path).map_err(|e| format!("rename jar into cache: {e}"))?;
    Ok(JpcLinuxAssets { jar_path, iso_path })
}

fn add_directory_to_jar<W: Write + std::io::Seek>(
    writer: &mut ZipWriter<W>,
    root: &Path,
    dir: &Path,
    opts: SimpleFileOptions,
) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("read dir {}: {e}", dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            add_directory_to_jar(writer, root, &path, opts)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("strip prefix: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let data = fs::read(&path).map_err(|e| format!("read class {rel}: {e}"))?;
            writer
                .start_file(&rel, opts)
                .map_err(|e| format!("start jar entry {rel}: {e}"))?;
            writer
                .write_all(&data)
                .map_err(|e| format!("write jar entry {rel}: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_jpc_linux_source_updates_cmpxchg8b_and_silence_targets() {
        let cmpxchg = concat!(
            "        long val2 = cpu.linearMemory.getQuadWord(op1.get(cpu));\n",
            "        if (val1 == val2)\n",
            "        {\n",
            "            cpu.zf(true);\n",
            "            long res = cpu.r_ecx.get32()& 0xffffffffL;\n",
            "            res = res << 32;\n",
            "            res |= (0xffffffffL & cpu.r_ebx.get32());\n",
            "            cpu.linearMemory.setQuadWord(op1.get(cpu), res);\n",
            "        }\n",
        );
        let patched = String::from_utf8(
            patch_jpc_linux_source(
                "org/jpc/emulator/execution/opcodes/pm/cmpxchg8b_M_mem.java",
                cmpxchg.as_bytes().to_vec(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(patched.contains("op1.get64(cpu)"));
        assert!(patched.contains("op1.set64(cpu, res)"));

        let fnsave = b"System.out.println(\"Warning: Using incomplete opcode: FNSAVE_108\");\n";
        let patched_fn = String::from_utf8(
            patch_jpc_linux_source(
                "org/jpc/emulator/execution/opcodes/pm/fnsave_o32_M_mem.java",
                fnsave.to_vec(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!patched_fn.contains("FNSAVE_108"));
    }
}
