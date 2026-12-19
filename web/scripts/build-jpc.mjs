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

const DOOM_ENTRY = {
  file: 'doom19s-dos.zip',
  url: 'https://archive.org/download/doom_20230531/doom_dos.ZIP',
  sha256: '9ed3172e728d403962f874eaba93b4b973af1e57a8608bd803fc6e02d137fbc6',
};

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

function readU32LE(buf, off) {
  return (buf[off] | (buf[off + 1] << 8) | (buf[off + 2] << 16) | (buf[off + 3] << 24)) >>> 0;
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

/** Extract files and first-level directories from JPC's FAT12 MBR `dosgames.img`. */
function extractFat12DiskImage(raw) {
  const partLba = readU32LE(raw, 446 + 8);
  const part = raw.subarray(partLba * 512);
  const bps = readU16LE(part, 11);
  const spc = part[13];
  const rsvd = readU16LE(part, 14);
  const nfats = part[16];
  const nroot = readU16LE(part, 17);
  const spf = readU16LE(part, 22);
  const fatOff = rsvd * bps;
  const rootOff = fatOff + nfats * spf * bps;
  const dataOff = rootOff + nroot * 32;
  const bpc = spc * bps;

  const readChain = (start, limit) => {
    const chunks = [];
    let total = 0;
    let c = start;
    let guard = 0;
    while (c >= 2 && c < 0xff8) {
      if (++guard > 4096) throw new Error('FAT12 cluster cycle detected');
      const pos = dataOff + (c - 2) * bpc;
      chunks.push(part.subarray(pos, pos + bpc));
      total += bpc;
      const eOff = fatOff + Math.floor((c * 3) / 2);
      const val = readU16LE(part, eOff);
      c = c & 1 ? val >>> 4 : val & 0xfff;
    }
    const out = new Uint8Array(limit !== undefined ? Math.min(limit, total) : total);
    let offset = 0;
    for (const chunk of chunks) {
      const remaining = out.length - offset;
      if (remaining <= 0) break;
      const slice = chunk.length > remaining ? chunk.subarray(0, remaining) : chunk;
      out.set(slice, offset);
      offset += slice.length;
    }
    return out;
  };

  const tree = new Map([['', []]]);
  const collect = (buf, dirName) => {
    for (let i = 0; i + 32 <= buf.length; i += 32) {
      const b0 = buf[i];
      if (b0 === 0) break;
      const attr = buf[i + 11];
      if (b0 === 0xe5 || attr === 0x0f || (attr & 0x08) !== 0) continue;
      const name = Buffer.from(buf.subarray(i, i + 8))
        .toString('ascii')
        .trim();
      const ext = Buffer.from(buf.subarray(i + 8, i + 11))
        .toString('ascii')
        .trim();
      const full = ext ? `${name}.${ext}` : name;
      if (full === '.' || full === '..') continue;
      const clus = readU16LE(buf, i + 26);
      const size = readU32LE(buf, i + 28);
      if ((attr & 0x10) !== 0) {
        if (dirName === '') {
          tree.set(full, []);
          collect(readChain(clus), full);
        }
      } else {
        tree.get(dirName).push([full, size === 0 ? new Uint8Array(0) : readChain(clus, size)]);
      }
    }
  };
  collect(part.subarray(rootOff, dataOff), '');
  return tree;
}

/** Build a 16 MiB MBR-partitioned FAT16 disk image from a `Map<dirName, [name83, Uint8Array][]>`. */
function buildFat16DiskImage(tree) {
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
  img.set(Buffer.from('DOSGAMES   ', 'ascii'), p + 43);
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

  const rootEntries = [makeDirent(Buffer.from('DOSGAMES   ', 'ascii'), 0x08, 0, 0)];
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

/** Build and cache the JPC + FreeDOS + Shareware DOOM v1.9 JAR for the Browser Desktop. */
export async function buildJpc(root, javaHome, asset) {
  const cacheDir = process.env.RISTRETTO_JPC_CACHE_DIR ?? join(homedir(), '.ristretto', 'jpc');
  mkdirSync(cacheDir, { recursive: true });

  const launcherPath = join(
    root,
    'examples',
    'jpc',
    'java',
    'org',
    'ristretto',
    'jpc',
    'RistrettoJpcLauncher.java',
  );
  const launcherSource = readFileSync(launcherPath);
  const launcherHash = sha256Hex(launcherSource).slice(0, 12);
  const cachedJarPath = join(cacheDir, `jpc-doom-${launcherHash}.jar`);

  let jarBytes;
  if (existsSync(cachedJarPath)) {
    jarBytes = new Uint8Array(readFileSync(cachedJarPath));
  } else {
    const jpcZipBytes = await loadVerified(cacheDir, JPC_ENTRY);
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
    let origDosGames;

    for (const [name, data] of Object.entries(jpcEntries)) {
      if (!name.startsWith(JPC_ENTRY.prefix) || name.endsWith('/')) continue;
      const rel = name.slice(JPC_ENTRY.prefix.length);
      if (
        rel.startsWith('src/') &&
        rel.endsWith('.java') &&
        !rel.startsWith('src/org/jpc/plugins/')
      ) {
        const dest = join(srcDir, rel.slice('src/'.length));
        mkdirSync(dirname(dest), { recursive: true });
        writeFileSync(dest, data);
        javaSources.push(dest);
      } else if (rel === 'resources/images/dosgames.img') {
        origDosGames = data;
      } else if (
        rel === 'resources/images/floppy.img' ||
        rel === 'resources/bios/bios.bin' ||
        rel === 'resources/bios/vgabios.bin' ||
        rel === 'resources/jpc.png'
      ) {
        jarFiles[rel] = [data, { mtime: ARCHIVE_MTIME }];
      }
    }

    if (!origDosGames) {
      throw new Error('Missing resources/images/dosgames.img in JPC archive');
    }

    const launcherDest = join(srcDir, 'org', 'ristretto', 'jpc', 'RistrettoJpcLauncher.java');
    mkdirSync(dirname(launcherDest), { recursive: true });
    writeFileSync(launcherDest, launcherSource);
    javaSources.push(launcherDest);

    const tree = extractFat12DiskImage(origDosGames);
    const doomEntries = unzipSync(doomZipBytes);
    const doomFiles = [];
    for (const [name, data] of Object.entries(doomEntries)) {
      if (name.endsWith('/')) continue;
      const base = name.split('/').pop().toUpperCase();
      doomFiles.push([base, data]);
    }
    tree.set('DOOM', doomFiles);
    const mergedHda = buildFat16DiskImage(tree);
    jarFiles['resources/images/dosgames.img'] = [mergedHda, { mtime: ARCHIVE_MTIME }];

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

  const entry = asset('jpc-doom.jar', jarBytes);
  const notices = [
    `\n=== JPC x86 PC Emulator ===\nSource: ${JPC_ENTRY.url}\nLicense: GNU General Public License v2 (University of Oxford / Ian Preston). Includes Bochs BIOS/VGABIOS (LGPL v2.1) and FreeDOS (GPL v2).`,
    `\n=== DOOM v1.9 Shareware ===\nSource: ${DOOM_ENTRY.url}\nLicense: Freely distributable shareware episode by id Software (1993-1995).`,
  ];
  return { entry, notices };
}
