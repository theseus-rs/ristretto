import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { unzipSync, zipSync } from 'fflate';
import { fetchArtifactBytes } from './build-languages.mjs';

const ARCHIVE_MTIME = new Date('2026-01-01T00:00:00Z');

const JPC_ENTRY = {
  file: 'jpc-58fd48803a44.zip',
  url: 'https://github.com/ianopolous/JPC/archive/58fd48803a4477e4f01a2f42d0346eace3c73b94.zip',
  sha256: '4bf575b7ed5b6f8ff5c6c21f511081730d345509628920794badd3457d6e63be',
  prefix: 'JPC-58fd48803a4477e4f01a2f42d0346eace3c73b94/',
};

const FREEDOS14_ENTRY = {
  file: 'FD14-FloppyEdition.zip',
  url: 'https://www.ibiblio.org/pub/micro/pc-stuff/freedos/files/distributions/1.4/FD14-FloppyEdition.zip',
  sha256: '45b1fa7c52dd996c3bfa5e352ffcd410781b952a6ad629f15a4c9ec4bbaefc5a',
  floppyEntry: '144m/x86BOOT.img',
};

const DOOM_ENTRY = {
  file: 'doom19s-dos.zip',
  url: 'https://archive.org/download/doom_20230531/doom_dos.ZIP',
  sha256: '9ed3172e728d403962f874eaba93b4b973af1e57a8608bd803fc6e02d137fbc6',
};

const JPC_AUDIO_PATCH_VERSION = 'audio-v1';

const DOOM_BAT = Buffer.from(
  '@echo off\r\nset BLASTER=A220 I7 D1 H5 T6\r\nc:\r\ncd \\doom\r\ndoom\r\n',
  'ascii',
);

function replaceOnce(src, needle, replacement, label) {
  const idx = src.indexOf(needle);
  if (idx < 0) {
    throw new Error(`Expected pattern not found while patching ${label}`);
  }
  return src.slice(0, idx) + replacement + src.slice(idx + needle.length);
}

/** Apply targeted audio reliability fixes to upstream JPC peripheral sources before compilation. */
function patchJpcAudioSource(srcRel, data) {
  if (srcRel === 'org/jpc/emulator/peripheral/AudioLayer.java') {
    let src = Buffer.from(data).toString('utf8');
    src = replaceOnce(
      src,
      '            audioThread = new Thread() {',
      '            audioThread = new Thread("JPC Audio") {',
      'AudioLayer.java thread',
    );
    src = replaceOnce(
      src,
      '                            try {Thread.sleep(20);} catch (Exception e){}',
      '                            try {Thread.sleep(4);} catch (Exception e){}',
      'AudioLayer.java sleep',
    );
    src = replaceOnce(
      src,
      '            audioBuffer = new byte[512]; // this needs to be smaller than buffer size passed into open other line.write will block\r\n            audioThread.start();',
      '            audioBuffer = new byte[1024];\r\n            audioThread.setDaemon(true);\r\n            audioThread.start();',
      'AudioLayer.java buffer',
    );
    src = replaceOnce(
      src,
      '    public static void stop() {\r\n        audioThreadExit = true;\r\n        try {audioThread.join(2000);} catch (Exception e){}\r\n        line.drain();\r\n        line.stop();\r\n    }',
      '    public static void stop() {\r\n        audioThreadExit = true;\r\n        Thread t = audioThread;\r\n        audioThread = null;\r\n        if (t != null) {\r\n            t.interrupt();\r\n            try {t.join(2000);} catch (Exception e){}\r\n        }\r\n        SourceDataLine l = line;\r\n        line = null;\r\n        if (l != null) {\r\n            try {l.stop();} catch (Exception e){}\r\n            try {l.close();} catch (Exception e){}\r\n        }\r\n    }',
      'AudioLayer.java stop',
    );
    return Buffer.from(src, 'utf8');
  }
  if (srcRel === 'org/jpc/emulator/peripheral/Midi.java') {
    let src = Buffer.from(data).toString('utf8');
    src = replaceOnce(
      src,
      'String dev = Option.mididevice.value("default");',
      'String dev = Option.mididevice.value("default");\r\n        if (dev.equalsIgnoreCase("none")) return;',
      'Midi.java mididevice none',
    );
    return Buffer.from(src, 'utf8');
  }
  if (srcRel === 'org/jpc/emulator/peripheral/Mixer.java') {
    let src = Buffer.from(data).toString('utf8');
    src = replaceOnce(
      src,
      '                if (mixpos < 10)\r\n                {\r\n                    System.out.printf("last[0]=%d diff[0]=%d diff_mull=%d \\n",last[0], diff[0], diff_mul);\r\n                System.out.printf("mixpos=%d 0=%d sample=%d volmul=%d\\n", mixpos, mixer.work[mixpos][0], sample, volmul[0]);\r\n                }\r\n',
      '',
      'Mixer.java debug printf',
    );
    return Buffer.from(src, 'utf8');
  }
  if (srcRel === 'org/jpc/emulator/peripheral/SBlaster.java') {
    let src = Buffer.from(data).toString('utf8');
    const helper = [
      '    private static int readDmaBytes(byte[] dst, int dstOff, int byteLen, boolean is16Bit) {',
      '        DMAController.DMAChannel ch = sb.dma.chan;',
      '        if (ch == null || byteLen <= 0) return 0;',
      '        int shift = is16Bit ? 1 : 0;',
      '        int dmaLen = (ch.baseWordCount + 1) << shift;',
      '        if (dmaLen <= 0) return 0;',
      '        int maxCopy = Math.min(byteLen, dst.length - dstOff);',
      '        int copied = 0;',
      '        while (copied < maxCopy) {',
      '            int avail = dmaLen - ch.currentWordCount;',
      '            if (avail <= 0) {',
      '                if ((ch.mode & 0x10) != 0) {',
      '                    ch.currentWordCount = 0;',
      '                    avail = dmaLen;',
      '                } else {',
      '                    break;',
      '                }',
      '            }',
      '            int chunk = Math.min(maxCopy - copied, avail);',
      '            ch.readMemory(dst, dstOff + copied, ch.currentWordCount, chunk);',
      '            ch.currentWordCount += chunk;',
      '            if (ch.currentWordCount >= dmaLen && (ch.mode & 0x10) != 0) {',
      '                ch.currentWordCount = 0;',
      '            }',
      '            copied += chunk;',
      '        }',
      '        return copied;',
      '    }',
      '',
      '    private static void GenerateDMASound(/*Bitu*/int size) {',
      '        if (size > DMA_BUFSIZE - sb.dma.remain_size) size = DMA_BUFSIZE - sb.dma.remain_size;',
    ].join('\r\n');
    src = replaceOnce(
      src,
      '    private static void GenerateDMASound(/*Bitu*/int size) {',
      helper,
      'SBlaster.java readDmaBytes',
    );
    src = src
      .replaceAll(
        'sb.dma.chan.readMemory(sb.dma.buf.b8, 0, sb.dma.position, size);',
        'readDmaBytes(sb.dma.buf.b8, 0, size, false);',
      )
      .replaceAll(
        'sb.dma.chan.readMemory(sb.dma.buf.b8, sb.dma.remain_size, sb.dma.position, size);',
        'readDmaBytes(sb.dma.buf.b8, sb.dma.remain_size, size, false);',
      )
      .replaceAll(
        'sb.dma.chan.readMemory(sb.dma.buf.b16tmp, sb.dma.remain_size, sb.dma.position, 2*size);',
        'readDmaBytes(sb.dma.buf.b16tmp, sb.dma.remain_size, 2*size, sb.dma.mode == DSP_DMA_16);',
      )
      .replaceAll(
        'sb.dma.chan.readMemory(sb.dma.buf.b16tmp, 0, sb.dma.position, 2*size);',
        'readDmaBytes(sb.dma.buf.b16tmp, 0, 2*size, sb.dma.mode == DSP_DMA_16);',
      )
      .replaceAll(
        'sb.dma.chan.readMemory(sb.dma.buf.b8, 0, sb.dma.position, val);',
        'readDmaBytes(sb.dma.buf.b8, 0, val, false);',
      );
    if (src.includes('sb.dma.chan.readMemory(')) {
      throw new Error('Unpatched sb.dma.chan.readMemory call remains in SBlaster.java');
    }
    return Buffer.from(src, 'utf8');
  }
  return data;
}

const FREEDOS14_CONFIG_SYS = Buffer.from(
  [
    '!COUNTRY=001,858:\\FREEDOS\\BIN\\COUNTRY.SYS',
    '!LASTDRIVE=Z',
    '!BUFFERS=20',
    '!FILES=40',
    'SHELL=\\FREEDOS\\BIN\\COMMAND.COM \\FREEDOS\\BIN /E:2048 /P=\\FDAUTO.BAT',
    '',
  ].join('\r\n'),
  'ascii',
);

const FREEDOS14_README_TXT = Buffer.from(
  [
    'FreeDOS 1.4 running inside the JPC x86 emulator on Ristretto.',
    '',
    'This clean 16 MiB FAT16 hard disk (C:) is ready for your DOS files.',
    'FreeDOS 1.4 system utilities live on A:\\FREEDOS\\BIN (already in PATH).',
    'Try commands such as VER, MEM, DIR A:\\FREEDOS\\BIN, or FDISK.',
    '',
  ].join('\r\n'),
  'ascii',
);

const sha256Hex = (bytes) => createHash('sha256').update(bytes).digest('hex');

async function loadVerified(cacheDir, entry) {
  const cachedPath = join(cacheDir, entry.file);
  if (existsSync(cachedPath)) {
    const bytes = readFileSync(cachedPath);
    if (sha256Hex(bytes) === entry.sha256) return new Uint8Array(bytes);
  }
  const bytes = await fetchArtifactBytes(entry);
  if (sha256Hex(bytes) !== entry.sha256) {
    throw new Error(`Checksum mismatch: ${entry.file}`);
  }
  const tmpPath = `${cachedPath}.tmp-${process.pid}`;
  writeFileSync(tmpPath, bytes);
  renameSync(tmpPath, cachedPath);
  return new Uint8Array(bytes);
}

function readU16LE(buf, off) {
  return buf[off] | (buf[off + 1] << 8);
}

function writeU16LE(buf, off, val) {
  buf[off] = val & 0xff;
  buf[off + 1] = (val >>> 8) & 0xff;
}

function writeU32LE(buf, off, val) {
  buf[off] = val & 0xff;
  buf[off + 1] = (val >>> 8) & 0xff;
  buf[off + 2] = (val >>> 16) & 0xff;
  buf[off + 3] = (val >>> 24) & 0xff;
}

/**
 * Patch the official FreeDOS 1.4 Floppy Edition `x86BOOT.img` (FAT12) in-place so it boots
 * straight to `A:\>` without pausing at the language menu or launching `SETUP.BAT`.
 */
function prepareFreeDos14BootFloppy(raw) {
  if (raw.length < 512) {
    throw new Error('FreeDOS 1.4 floppy image is smaller than one sector');
  }
  const img = new Uint8Array(raw);
  const bps = readU16LE(img, 11);
  const spc = img[13];
  const rsvd = readU16LE(img, 14);
  const nfats = img[16];
  const nroot = readU16LE(img, 17);
  const spf = readU16LE(img, 22);
  if (!bps || !spc || !nfats || !nroot || !spf) {
    throw new Error('Invalid FAT12 BPB in FreeDOS 1.4 floppy image');
  }
  const rootOff = (rsvd + nfats * spf) * bps;
  const dataOff = rootOff + nroot * 32;
  const bpc = spc * bps;
  if (dataOff > img.length) {
    throw new Error('FreeDOS 1.4 FAT12 root directory exceeds image bounds');
  }
  if (FREEDOS14_CONFIG_SYS.length > bpc) {
    throw new Error('Replacement FDCONFIG.SYS exceeds FAT12 cluster size');
  }

  let patchedConfig = false;
  let removedSetup = false;
  for (let off = rootOff; off + 32 <= dataOff; off += 32) {
    if (img[off] === 0) break;
    const name = Buffer.from(img.subarray(off, off + 11)).toString('ascii');
    if (name === 'FDCONFIGSYS') {
      const clus = readU16LE(img, off + 26);
      if (clus < 2) {
        throw new Error('Invalid starting cluster for FDCONFIG.SYS');
      }
      const fileOff = dataOff + (clus - 2) * bpc;
      if (fileOff + bpc > img.length) {
        throw new Error('FDCONFIG.SYS cluster out of bounds');
      }
      img.fill(0, fileOff, fileOff + bpc);
      img.set(FREEDOS14_CONFIG_SYS, fileOff);
      writeU32LE(img, off + 28, FREEDOS14_CONFIG_SYS.length);
      patchedConfig = true;
    } else if (name === 'SETUP   BAT') {
      img[off] = 0xe5;
      removedSetup = true;
    }
  }

  if (!patchedConfig) {
    throw new Error('FDCONFIG.SYS not found in FreeDOS 1.4 boot floppy');
  }
  if (!removedSetup) {
    throw new Error('SETUP.BAT not found in FreeDOS 1.4 boot floppy');
  }
  return img;
}

/** Build a 16 MiB MBR-partitioned FAT16 disk image from a `Map<dirName, [name83, Uint8Array][]>`. */
function buildFat16DiskImage(tree, volumeLabel = 'FREEDOS    ') {
  const labelBytes = Buffer.from(volumeLabel.toUpperCase().slice(0, 11).padEnd(11, ' '), 'ascii');
  const cyls = 32;
  const heads = 16;
  const spt = 63;
  const totalSectors = cyls * heads * spt;
  const partLba = spt;
  const partSectors = totalSectors - partLba;
  const img = new Uint8Array(totalSectors * 512);

  const lbaToChs = (lba) => {
    const c = Math.floor(lba / (heads * spt));
    const h = Math.floor(lba / spt) % heads;
    const s = (lba % spt) + 1;
    return [h, (s & 0x3f) | ((c >>> 2) & 0xc0), c & 0xff];
  };

  const [sh, ss, sc] = lbaToChs(partLba);
  const [eh, es, ec] = lbaToChs(totalSectors - 1);
  img[446] = 0x80;
  img[447] = sh;
  img[448] = ss;
  img[449] = sc;
  img[450] = 0x04;
  img[451] = eh;
  img[452] = es;
  img[453] = ec;
  writeU32LE(img, 454, partLba);
  writeU32LE(img, 458, partSectors);
  img[510] = 0x55;
  img[511] = 0xaa;

  const p = partLba * 512;
  const spc = 4;
  const rsvd = 1;
  const nfats = 2;
  const nroot = 512;
  const spf = 32;
  img.set([0xeb, 0x3c, 0x90], p);
  img.set(Buffer.from('MSDOS5.0', 'ascii'), p + 3);
  writeU16LE(img, p + 11, 512);
  img[p + 13] = spc;
  writeU16LE(img, p + 14, rsvd);
  img[p + 16] = nfats;
  writeU16LE(img, p + 17, nroot);
  writeU16LE(img, p + 19, partSectors);
  img[p + 21] = 0xf8;
  writeU16LE(img, p + 22, spf);
  writeU16LE(img, p + 24, spt);
  writeU16LE(img, p + 26, heads);
  writeU32LE(img, p + 28, partLba);
  writeU32LE(img, p + 32, 0);
  img[p + 36] = 0x80;
  img[p + 38] = 0x29;
  writeU32LE(img, p + 39, 0x03721917);
  img.set(labelBytes, p + 43);
  img.set(Buffer.from('FAT16   ', 'ascii'), p + 54);
  img[p + 510] = 0x55;
  img[p + 511] = 0xaa;

  const fat0Off = p + rsvd * 512;
  const fat1Off = fat0Off + spf * 512;
  const rootOff = fat0Off + nfats * spf * 512;
  const dataOff = rootOff + nroot * 32;
  const bpc = spc * 512;

  const fat = new Uint16Array(spf * 256);
  fat[0] = 0xfff8;
  fat[1] = 0xffff;
  let nextClus = 2;

  const allocWrite = (data) => {
    if (data.length === 0) return 0;
    const needed = Math.ceil(data.length / bpc);
    const first = nextClus;
    for (let i = 0; i < needed; i++) {
      const c = nextClus++;
      fat[c] = i + 1 < needed ? c + 1 : 0xffff;
      const start = i * bpc;
      const chunk = data.subarray(start, Math.min(start + bpc, data.length));
      img.set(chunk, dataOff + (c - 2) * bpc);
    }
    return first;
  };

  const format83 = (name) => {
    const upper = name.toUpperCase();
    const dot = upper.indexOf('.');
    const base = (dot >= 0 ? upper.slice(0, dot) : upper).slice(0, 8).padEnd(8, ' ');
    const ext = (dot >= 0 ? upper.slice(dot + 1) : '').slice(0, 3).padEnd(3, ' ');
    return Buffer.from(base + ext, 'ascii');
  };

  const makeDirent = (name83, attr, clus, size) => {
    const e = new Uint8Array(32);
    e.set(name83, 0);
    e[11] = attr;
    writeU16LE(e, 22, 0x6000);
    writeU16LE(e, 24, 0x4277);
    writeU16LE(e, 26, clus);
    writeU32LE(e, 28, size);
    return e;
  };

  const rootEntries = [makeDirent(labelBytes, 0x08, 0, 0)];
  for (const [fname, fdata] of tree.get('') ?? []) {
    const c = allocWrite(fdata);
    rootEntries.push(makeDirent(format83(fname), 0x20, c, fdata.length));
  }

  for (const [dname, files] of [...tree.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (!dname) continue;
    const dirEntries = [];
    for (const [fname, fdata] of files) {
      const c = allocWrite(fdata);
      dirEntries.push(makeDirent(format83(fname), 0x20, c, fdata.length));
    }
    const dirData = new Uint8Array(64 + dirEntries.length * 32);
    let pos = 64;
    for (const de of dirEntries) {
      dirData.set(de, pos);
      pos += 32;
    }
    const dclus = allocWrite(dirData);
    const dpos = dataOff + (dclus - 2) * bpc;
    img.set(makeDirent(Buffer.from('.          ', 'ascii'), 0x10, dclus, 0), dpos);
    img.set(makeDirent(Buffer.from('..         ', 'ascii'), 0x10, 0, 0), dpos + 32);
    rootEntries.push(makeDirent(format83(dname), 0x10, dclus, 0));
  }

  let rpos = rootOff;
  for (const re of rootEntries) {
    img.set(re, rpos);
    rpos += 32;
  }
  const fatBytes = new Uint8Array(fat.buffer, fat.byteOffset, fat.byteLength);
  img.set(fatBytes, fat0Off);
  img.set(fatBytes, fat1Off);
  return img;
}

/** Build and cache the JPC + FreeDOS 1.4 + Linux + Shareware DOOM v1.9 JAR for Browser Desktop. */
export async function buildJpc(root, javaHome, asset) {
  const cacheDir = process.env.RISTRETTO_JPC_CACHE_DIR ?? join(homedir(), '.ristretto', 'jpc');
  mkdirSync(cacheDir, { recursive: true });

  const launcherPath = join(
    root,
    'examples',
    'jpc_doom',
    'java',
    'org',
    'ristretto',
    'jpc',
    'RistrettoJpcLauncher.java',
  );
  const launcherSource = readFileSync(launcherPath);
  const bundleHash = createHash('sha256')
    .update(launcherSource)
    .update(FREEDOS14_ENTRY.sha256)
    .update(FREEDOS14_CONFIG_SYS)
    .update(JPC_ENTRY.sha256)
    .update(DOOM_ENTRY.sha256)
    .update(JPC_AUDIO_PATCH_VERSION)
    .update(DOOM_BAT)
    .digest('hex')
    .slice(0, 12);
  const cachedJarPath = join(cacheDir, `jpc-${bundleHash}.jar`);

  let jarBytes;
  if (existsSync(cachedJarPath)) {
    jarBytes = new Uint8Array(readFileSync(cachedJarPath));
  } else {
    const jpcZipBytes = await loadVerified(cacheDir, JPC_ENTRY);
    const freeDos14ZipBytes = await loadVerified(cacheDir, FREEDOS14_ENTRY);
    const doomZipBytes = await loadVerified(cacheDir, DOOM_ENTRY);

    const workDir = join(root, 'target', 'playground-jpc');
    const srcDir = join(workDir, 'src');
    const classesDir = join(workDir, 'classes');
    rmSync(workDir, { recursive: true, force: true });
    mkdirSync(srcDir, { recursive: true });
    mkdirSync(classesDir, { recursive: true });

    const jpcEntries = unzipSync(jpcZipBytes);
    const javaSources = [];
    const jarFiles = {};
    let foundLinuxImg = false;

    for (const [name, data] of Object.entries(jpcEntries)) {
      if (!name.startsWith(JPC_ENTRY.prefix) || name.endsWith('/')) continue;
      const rel = name.slice(JPC_ENTRY.prefix.length);
      if (
        rel.startsWith('src/') &&
        rel.endsWith('.java') &&
        !rel.startsWith('src/org/jpc/plugins/')
      ) {
        const srcRel = rel.slice('src/'.length);
        const dest = join(srcDir, srcRel);
        mkdirSync(dirname(dest), { recursive: true });
        writeFileSync(dest, patchJpcAudioSource(srcRel, data));
        javaSources.push(dest);
      } else if (
        rel === 'resources/images/floppy.img' ||
        rel === 'resources/images/linux.img' ||
        rel === 'resources/bios/bios.bin' ||
        rel === 'resources/bios/vgabios.bin' ||
        rel === 'resources/jpc.png'
      ) {
        if (rel === 'resources/images/linux.img') {
          foundLinuxImg = true;
        }
        jarFiles[rel] = [data, { mtime: ARCHIVE_MTIME }];
      }
    }

    if (!foundLinuxImg) {
      throw new Error('Missing resources/images/linux.img in JPC archive');
    }

    // Extract and patch official FreeDOS 1.4 Floppy Edition boot disk (no games).
    const freeDos14Entries = unzipSync(freeDos14ZipBytes);
    const rawFreeDos14 = freeDos14Entries[FREEDOS14_ENTRY.floppyEntry];
    if (!rawFreeDos14) {
      throw new Error(`Missing ${FREEDOS14_ENTRY.floppyEntry} in ${FREEDOS14_ENTRY.file}`);
    }
    jarFiles['resources/images/freedos14.img'] = [
      prepareFreeDos14BootFloppy(rawFreeDos14),
      { mtime: ARCHIVE_MTIME },
    ];

    // Clean 16 MiB FAT16 hard-disk image (C:) for FreeDOS 1.4 without any games.
    const freeDosHdaTree = new Map([['', [['README.TXT', new Uint8Array(FREEDOS14_README_TXT)]]]]);
    jarFiles['resources/images/freedos-hda.img'] = [
      buildFat16DiskImage(freeDosHdaTree, 'FREEDOS    '),
      { mtime: ARCHIVE_MTIME },
    ];

    const launcherDest = join(srcDir, 'org', 'ristretto', 'jpc', 'RistrettoJpcLauncher.java');
    mkdirSync(dirname(launcherDest), { recursive: true });
    writeFileSync(launcherDest, launcherSource);
    javaSources.push(launcherDest);

    // Build a clean Shareware-DOOM-only FAT16 hard-disk image (no third-party commercial games).
    const doomTree = new Map([['', [['DOOM.BAT', new Uint8Array(DOOM_BAT)]]]]);
    const doomEntries = unzipSync(doomZipBytes);
    const doomFiles = [];
    for (const [name, data] of Object.entries(doomEntries)) {
      if (name.endsWith('/')) continue;
      const base = name.split('/').pop().toUpperCase();
      doomFiles.push([base, data]);
    }
    doomTree.set('DOOM', doomFiles);
    jarFiles['resources/images/doom.img'] = [
      buildFat16DiskImage(doomTree, 'DOOM       '),
      { mtime: ARCHIVE_MTIME },
    ];

    const argFile = join(workDir, 'sources.txt');
    writeFileSync(
      argFile,
      javaSources.map((p) => `"${p.replaceAll('\\', '/')}"`).join('\n') + '\n',
    );
    execFileSync(
      join(javaHome, 'bin', process.platform === 'win32' ? 'javac.exe' : 'javac'),
      ['--release', '8', '-nowarn', '-Xlint:none', '-d', classesDir, `@${argFile}`],
      { stdio: 'inherit' },
    );

    const collectClasses = (dir, prefix = '') => {
      for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
        a.name.localeCompare(b.name),
      )) {
        const rel = prefix + entry.name;
        const full = join(dir, entry.name);
        if (entry.isDirectory()) collectClasses(full, `${rel}/`);
        else jarFiles[rel] = [new Uint8Array(readFileSync(full)), { mtime: ARCHIVE_MTIME }];
      }
    };
    collectClasses(classesDir);

    jarFiles['META-INF/MANIFEST.MF'] = [
      new Uint8Array(
        Buffer.from(
          'Manifest-Version: 1.0\r\nMain-Class: org.ristretto.jpc.RistrettoJpcLauncher\r\n',
          'utf8',
        ),
      ),
      { mtime: ARCHIVE_MTIME },
    ];

    jarBytes = zipSync(jarFiles, { level: 6 });
    const tmpJar = `${cachedJarPath}.tmp-${process.pid}`;
    writeFileSync(tmpJar, jarBytes);
    renameSync(tmpJar, cachedJarPath);
  }

  const entry = asset('jpc.jar', jarBytes);
  const notices = [
    `\n=== JPC x86 PC Emulator ===\nSource: ${JPC_ENTRY.url}\nLicense: GNU General Public License v2 (University of Oxford / Ian Preston). Includes Bochs BIOS/VGABIOS (LGPL v2.1) and Linux x86 image (GPL v2).`,
    `\n=== FreeDOS 1.4 ===\nSource: ${FREEDOS14_ENTRY.url}\nLicense: GNU General Public License v2 (https://www.freedos.org/).`,
    `\n=== DOOM v1.9 Shareware ===\nSource: ${DOOM_ENTRY.url}\nLicense: Freely distributable shareware episode by id Software (1993-1995).`,
  ];
  return { entry, notices };
}
