#!/usr/bin/env python3
"""Strict PlayStation 2 R5900 Emotion Engine ISA auditor for MIPS32 LE ELF binaries.

Scans every 32-bit instruction word in executable ELF sections (`SHF_EXECINSTR`) and enforces:
  - Zero MIPS32 `SPECIAL2` (`0x1C`: `mul`/`clz`/`clo`) outside explicitly guarded R5900 MMI0..3
    (`funct` in 0x08/0x09/0x28/0x29) inside `r5900_mmi` symbols
  - Zero MIPS32r2 `SPECIAL3` (`0x1F`: `seb`/`seh`/`ext`/`ins`/`wsbh`) outside aligned R5900 `sq`
    (`rs != 0`, `-256 <= imm <= 256`, `(imm & 0xF) == 0`) inside `r5900_mmi` symbols and the
    kernel-emulated `rdhwr $v1, $29` (`0x7c03e83b`) TLS sequence
  - Zero MIPS32r2 `rotr`/`rotrv`, `synci`, `lld`/`scd`, `movf`/`movt`, `dmult`/`ddiv`, and all
    COP1 / COP1X FPU instructions
  - Zero unmitigated pure R5900 short loops (backward conditional branch `-5 <= disp < 0` with
    no internal branch/jump and a non-`nop` delay slot).
"""

import shutil
import struct
import subprocess
import sys
from collections import Counter


def load_mmi_ranges(elf_path: str) -> list[tuple[int, int, str]]:
    """Collect [start, end) virtual address ranges for runtime-detected R5900 MMI symbols."""
    ranges: list[tuple[int, int, str]] = []
    nm_bin = (
        shutil.which("mipsel-linux-gnu-nm")
        or shutil.which("llvm-nm")
        or shutil.which("nm")
    )
    if not nm_bin:
        print(
            "[warn] audit-r5900-elf.py: no nm tool found (checked mipsel-linux-gnu-nm, llvm-nm, nm); "
            "guarded MMI symbol ranges unavailable",
            file=sys.stderr,
        )
        return ranges
    try:
        out = subprocess.check_output(
            [nm_bin, "-S", "--defined-only", elf_path],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        return ranges
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 4:
            name = parts[3]
            if "r5900_mmi" in name or "mmi_copy" in name:
                addr = int(parts[0], 16)
                size = int(parts[1], 16)
                if size > 0:
                    ranges.append((addr, addr + size, name))
    return ranges


def in_mmi_range(addr: int, ranges: list[tuple[int, int, str]]) -> bool:
    for lo, hi, _ in ranges:
        if lo <= addr < hi:
            return True
    return False


def is_branch_or_jump(word: int) -> bool:
    """Return True if `word` is any MIPS branch, jump, or syscall/trap transfer."""
    op = (word >> 26) & 0x3F
    rt = (word >> 16) & 0x1F
    funct = word & 0x3F
    if op == 0x00 and funct in (0x08, 0x09):  # jr, jalr
        return True
    if op in (0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x14, 0x15, 0x16, 0x17):
        return True
    if op == 0x01 and rt in (0x00, 0x01, 0x02, 0x03, 0x10, 0x11, 0x12, 0x13):
        return True
    return False


def classify_word(word: int) -> str:
    """Return 'ok', 'll_sc', 'rdhwr_tls', 'R5900_MMI', 'R5900_LQ', 'R5900_SQ', or FORBIDDEN_*."""
    op = (word >> 26) & 0x3F
    rs = (word >> 21) & 0x1F
    rt = (word >> 16) & 0x1F
    sa = (word >> 6) & 0x1F
    funct = word & 0x3F

    if op == 0x01 and rt == 0x1F:
        return "FORBIDDEN_SYNCI"
    if op == 0x1C:
        # R5900 MMI0/1/2/3 integer SIMD encodings (`funct` in 0x08/0x09/0x28/0x29: pand/por/pxor/pnor)
        # are allowed ONLY inside explicitly guarded `r5900_mmi` symbols; MIPS32 `mul`/`clz`/`clo`
        # are forbidden everywhere.
        if funct in (0x08, 0x09, 0x28, 0x29):
            return "R5900_MMI"
        return "FORBIDDEN_SPECIAL2"
    if op == 0x1F:
        # `0x7c03e83b` is `rdhwr $v1, $29` (POSIX TLS thread pointer). On R5900 it decodes as
        # `sq $v1, -6085($zero)` (unaligned kseg3 store -> synchronous AdES trap) which
        # `frno7/linux` `do_ade()` explicitly catches and emulates via `simulate_rdhwr()`.
        if word == 0x7C03E83B:
            return "rdhwr_tls"
        # Explicitly reject MIPS32r2 `bshfl` (`seb`, `seh`, `wsbh`: rs == 0, funct == 0x20)
        # and `ext`/`ins` (`funct` in 0x00, 0x04 with nonzero bits [15:6]).
        if rs == 0 and funct == 0x20 and sa in (0x02, 0x10, 0x18):
            return "FORBIDDEN_SPECIAL3"
        imm16 = struct.unpack("<h", struct.pack("<H", word & 0xFFFF))[0]
        # R5900 `sq` inside guarded MMI helpers uses a non-zero base pointer and a small 16-byte
        # aligned displacement (`-256 <= imm16 <= 256`, `(imm16 & 0xF) == 0`).
        if rs != 0 and -256 <= imm16 <= 256 and (imm16 & 0xF) == 0:
            return "R5900_SQ"
        return "FORBIDDEN_SPECIAL3"
    if op == 0x1E:
        return "R5900_LQ"
    if op in (0x11, 0x13, 0x31, 0x35, 0x39, 0x3D):
        return "FORBIDDEN_COP1_FPU"
    if op == 0x00 and funct in (0x08, 0x09) and sa != 0:
        return "FORBIDDEN_JR_HB"
    if op == 0x00 and funct == 0x01:
        return "FORBIDDEN_MOVCI"
    if op == 0x00 and funct in (0x1C, 0x1D, 0x1E, 0x1F):
        return "FORBIDDEN_DMULT_DDIV"
    if op == 0x00 and funct == 0x02 and rs != 0:
        return "FORBIDDEN_ROTR"
    if op == 0x00 and funct == 0x06 and sa != 0:
        return "FORBIDDEN_ROTRV"
    if op in (0x34, 0x3C):
        return "FORBIDDEN_LLD_SCD"
    if op in (0x30, 0x38):
        return "ll_sc"
    return "ok"


def audit_elf(elf_path: str) -> int:
    with open(elf_path, "rb") as f:
        data = f.read()
    if len(data) < 52 or data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        print(f"[error] {elf_path}: not a 32-bit little-endian ELF", file=sys.stderr)
        return 2
    e_machine = struct.unpack_from("<H", data, 18)[0]
    if e_machine != 8:  # EM_MIPS
        print(
            f"[error] {elf_path}: unexpected e_machine={e_machine} (expected EM_MIPS=8)",
            file=sys.stderr,
        )
        return 2

    e_shoff = struct.unpack_from("<I", data, 32)[0]
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", data, 46)
    if (
        e_shoff == 0
        or e_shnum == 0
        or e_shentsize < 40
        or e_shoff + e_shnum * e_shentsize > len(data)
        or e_shstrndx >= e_shnum
    ):
        print(
            f"[error] {elf_path}: missing or malformed ELF section headers "
            f"(shoff={e_shoff}, shnum={e_shnum}, shentsize={e_shentsize}, shstrndx={e_shstrndx})",
            file=sys.stderr,
        )
        return 2
    shstr_off = struct.unpack_from("<I", data, e_shoff + e_shstrndx * e_shentsize + 16)[0]
    if shstr_off >= len(data):
        print(f"[error] {elf_path}: malformed section string table offset {shstr_off}", file=sys.stderr)
        return 2

    mmi_ranges = load_mmi_ranges(elf_path)
    counts = Counter()
    bad_samples: list[tuple[int, int, str, str]] = []
    short_loop_samples: list[tuple[int, int, int, int, str]] = []
    short_loops_total = 0
    unmitigated_short_loops = 0
    total_insns = 0

    for idx in range(e_shnum):
        off = e_shoff + idx * e_shentsize
        sh_name, sh_type, sh_flags, sh_addr, sh_offset, sh_size = struct.unpack_from(
            "<IIIIII", data, off
        )
        # SHT_PROGBITS (1) + SHF_EXECINSTR (0x4)
        if sh_type != 1 or (sh_flags & 0x4) == 0 or sh_size == 0:
            continue
        end_name = data.find(b"\x00", shstr_off + sh_name)
        sec_name = data[shstr_off + sh_name : end_name].decode("ascii", errors="replace")

        sec_len = sh_size & ~3
        if sh_offset + sec_len > len(data):
            print(
                f"[error] {elf_path}: executable section '{sec_name}' exceeds file bounds",
                file=sys.stderr,
            )
            return 2
        sec_bytes = data[sh_offset : sh_offset + sec_len]
        words = [
            struct.unpack_from("<I", sec_bytes, rel)[0] for rel in range(0, sec_len, 4)
        ]
        n_words = len(words)
        total_insns += n_words

        for i, word in enumerate(words):
            vaddr = sh_addr + i * 4
            cat = classify_word(word)
            if cat.startswith("FORBIDDEN") or cat in ("R5900_MMI", "R5900_LQ", "R5900_SQ"):
                if in_mmi_range(vaddr, mmi_ranges) and cat in (
                    "R5900_MMI",
                    "R5900_LQ",
                    "R5900_SQ",
                ):
                    counts["guarded_r5900_mmi"] += 1
                else:
                    counts[cat] += 1
                    if len(bad_samples) < 20:
                        bad_samples.append((vaddr, word, cat, sec_name))
            else:
                counts[cat] += 1

            # Check backward branches <= 5 instructions (R5900 BTAC short-loop erratum),
            # including unconditional `b` (`beq $zero, $zero`), MIPS II branch-likely opcodes
            # (0x14..=0x17), and excluding REGIMM traps/synci.
            op = (word >> 26) & 0x3F
            rt = (word >> 16) & 0x1F
            is_regimm_branch = op == 0x01 and rt in (
                0x00, 0x01, 0x02, 0x03, 0x10, 0x11, 0x12, 0x13
            )
            if is_regimm_branch or op in (0x04, 0x05, 0x06, 0x07, 0x14, 0x15, 0x16, 0x17):
                disp = struct.unpack("<h", struct.pack("<H", word & 0xFFFF))[0]
                if -5 <= disp < 0:
                    short_loops_total += 1
                    target_i = i + 1 + disp
                    delay_word = words[i + 1] if (i + 1) < n_words else 0
                    # Pure R5900 short loop: no intervening branch/jump in [target_i, i)
                    # and a non-`nop` delay slot (R5900 BTAC silicon erratum trigger).
                    if target_i >= 0 and delay_word != 0:
                        has_inner_branch = any(
                            is_branch_or_jump(words[k]) for k in range(target_i, i)
                        )
                        if not has_inner_branch:
                            unmitigated_short_loops += 1
                            if len(short_loop_samples) < 20:
                                short_loop_samples.append(
                                    (vaddr, word, delay_word, disp, sec_name)
                                )

    illegal = sum(
        v
        for k, v in counts.items()
        if k.startswith("FORBIDDEN") or k in ("R5900_MMI", "R5900_LQ", "R5900_SQ")
    )
    print(f"=== Strict R5900 ISA Audit: {elf_path} ===")
    print(f"  total_exec_insns:        {total_insns}")
    print(f"  illegal_r5900:           {illegal}")
    print(f"  unmitigated_short_loops: {unmitigated_short_loops} (total <=5 insn loops: {short_loops_total})")
    print(f"  guarded_r5900_mmi:       {counts['guarded_r5900_mmi']} (in {len(mmi_ranges)} MMI symbols)")
    print(f"  ll_sc_emulated:          {counts['ll_sc']}")
    print(f"  rdhwr_tls_emulated:      {counts['rdhwr_tls']}")
    for k, v in sorted(counts.items()):
        if k.startswith("FORBIDDEN") or k in ("R5900_MMI", "R5900_LQ", "R5900_SQ"):
            print(f"  [FAIL] {k}: {v}")
    for vaddr, word, cat, sec in bad_samples:
        print(f"    sample 0x{vaddr:08x} ({sec}): 0x{word:08x}  {cat}")
    for vaddr, word, delay_word, disp, sec in short_loop_samples:
        print(
            f"    short-loop 0x{vaddr:08x} ({sec}): br=0x{word:08x} delay=0x{delay_word:08x} disp={disp}"
        )
    if total_insns == 0:
        print(f"[error] {elf_path}: scanned 0 executable instructions", file=sys.stderr)
        return 1
    return 0 if (illegal == 0 and unmitigated_short_loops == 0) else 1


if __name__ == "__main__":
    if len(sys.argv) < 2:
        print("Usage: audit-r5900-elf.py <elf> [elf2 ...]", file=sys.stderr)
        sys.exit(2)
    rc = 0
    for path in sys.argv[1:]:
        rc |= audit_elf(path)
    sys.exit(rc)
