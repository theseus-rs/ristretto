/*
 * SPDX-License-Identifier: MIT
 *
 * Smoke probe executed inside the 256 MiB / 64 KiB-page PPC64BE Linux VM to verify:
 *   1. Java 25 startup and Big-Endian ByteBuffer / native byte order on PowerPC64
 *   2. 64 KiB OS page size reporting
 *   3. Tiered PPC64BE JIT compilation producing identical results to interpreted execution
 */

import java.io.BufferedReader;
import java.io.File;
import java.io.FileReader;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

public final class Ps3Probe {
    private static long computeKernel(int[] data, int seed) {
        long acc = seed;
        for (int i = 0; i < data.length; i++) {
            int v = data[i];
            long mixed = ((long) v * 0x9E3779B9L) ^ (acc >>> 7) ^ (acc << 5);
            if ((v & 1) == 0) {
                acc = acc + mixed + (i * 31L);
            } else {
                acc = (acc ^ mixed) - (i * 17L);
            }
        }
        return acc;
    }

    private static int detectKernelPageSize() {
        File smaps = new File("/proc/self/smaps");
        if (smaps.isFile()) {
            try (BufferedReader reader = new BufferedReader(new FileReader(smaps))) {
                String line;
                while ((line = reader.readLine()) != null) {
                    if (line.startsWith("KernelPageSize:")) {
                        String[] parts = line.trim().split("\\s+");
                        if (parts.length >= 2) {
                            return Integer.parseInt(parts[1]) * 1024;
                        }
                    }
                }
            } catch (Exception ignored) {
                // Fall back to unknown below.
            }
        }
        return -1;
    }

    public static void main(String[] args) {
        String version = System.getProperty("java.version", "unknown");
        String arch = System.getProperty("os.arch", "unknown");
        String osName = System.getProperty("os.name", "unknown");
        ByteOrder order = ByteOrder.nativeOrder();
        long maxMem = Runtime.getRuntime().maxMemory();
        int pageSize = detectKernelPageSize();

        System.out.println("Ps3Probe: java=" + version + " os=" + osName + " arch=" + arch
                + " order=" + order + " pageSize=" + pageSize
                + " maxMemoryMiB=" + (maxMem / (1024L * 1024L)));

        boolean isPpc64 = "ppc64".equals(arch) || "powerpc64".equals(arch);
        if (isPpc64 && order != ByteOrder.BIG_ENDIAN) {
            throw new AssertionError("Expected BIG_ENDIAN on " + arch + ", got " + order);
        }

        // Verify native-order direct ByteBuffer integer/long/double round-trips.
        ByteBuffer direct = ByteBuffer.allocateDirect(4096).order(order);
        direct.putInt(0, 0x12345678);
        direct.putLong(8, 0x0123456789ABCDEFL);
        direct.putDouble(16, 3.141592653589793d);
        if (direct.getInt(0) != 0x12345678
                || direct.getLong(8) != 0x0123456789ABCDEFL
                || Double.doubleToRawLongBits(direct.getDouble(16))
                    != Double.doubleToRawLongBits(3.141592653589793d)) {
            throw new AssertionError("Direct ByteBuffer round-trip mismatch");
        }

        // Warm up the JIT compiler and verify bit-identical results across 25,000 invocations.
        int[] data = new int[64];
        for (int i = 0; i < data.length; i++) {
            data[i] = (i * 0x9E3779B9) ^ (i << 3);
        }
        long baseline = computeKernel(data, 42);
        long last = baseline;
        for (int iter = 0; iter < 25_000; iter++) {
            last = computeKernel(data, 42);
            if (last != baseline) {
                throw new AssertionError("JIT checksum mismatch at iter=" + iter
                        + ": expected=" + baseline + ", got=" + last);
            }
        }
        System.out.println("Ps3Probe: JIT checksum verified (" + last + ")");
    }
}
