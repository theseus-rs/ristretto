import java.nio.ByteOrder;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

public final class Ps2Probe {
    private final byte[] buf = new byte[4096];

    // Exact JPC LazyCodeBlockMemory.getDoubleWord / setDoubleWord patterns (tests byte_array_peephole + MIPS lwl/lwr/swl/swr)
    public int getDoubleWord(int offset) {
        int result = 255 & this.buf[offset];
        offset++;
        result |= (255 & this.buf[offset]) << 8;
        offset++;
        result |= (255 & this.buf[offset]) << 16;
        offset++;
        result |= this.buf[offset] << 24;
        return result;
    }

    public void setDoubleWord(int offset, int data) {
        this.buf[offset] = (byte) data;
        offset++;
        data >>= 8;
        this.buf[offset] = (byte) data;
        offset++;
        data >>= 8;
        this.buf[offset] = (byte) data;
        offset++;
        data >>= 8;
        this.buf[offset] = (byte) data;
    }

    public int getWord(int offset) {
        int result = 255 & this.buf[offset];
        offset++;
        result |= (255 & this.buf[offset]) << 8;
        return result;
    }

    public void setWord(int offset, int data) {
        this.buf[offset] = (byte) data;
        offset++;
        this.buf[offset] = (byte) (data >> 8);
    }

    static long hotLongLoop(int n) {
        long acc = 0x1234_5678_9ABC_DEF0L;
        for (int i = 1; i <= n; i++) {
            acc = (acc + ((long) i * 0x0100_0000_0003L)) ^ (acc >>> (i & 31));
            if ((i & 63) == 0) {
                acc += (acc / 7L) - (acc % 13L);
            }
        }
        return acc;
    }

    static double hotSoftFloatLoop(int n) {
        double d = 1.25;
        float f = 0.5f;
        for (int i = 1; i <= n; i++) {
            d = (d * 1.0001) + ((double) i * 0.001) - (f * 0.25);
            f = (float) (f + 0.125f - (d > 100.0 ? 0.5f : 0.0f));
            if (d > 1000.0) d = d / 3.0;
        }
        return d + f;
    }

    static int testFloatEdgeCases(double nan, double posInf, double negInf, float fnan) {
        int mask = 0;
        if (Double.isNaN(nan)) mask |= 1;
        if (!(nan == nan)) mask |= 2;
        if ((int) nan == 0) mask |= 4;
        if ((long) nan == 0L) mask |= 8;
        if ((int) posInf == Integer.MAX_VALUE) mask |= 16;
        if ((int) negInf == Integer.MIN_VALUE) mask |= 32;
        if ((long) posInf == Long.MAX_VALUE) mask |= 64;
        if ((long) negInf == Long.MIN_VALUE) mask |= 128;
        if ((int) fnan == 0 && (long) fnan == 0L) mask |= 256;
        if ((int) Float.POSITIVE_INFINITY == Integer.MAX_VALUE) mask |= 512;
        if ((int) Float.NEGATIVE_INFINITY == Integer.MIN_VALUE) mask |= 1024;
        return mask;
    }

    static synchronized int syncInc(int x) {
        return x + 1;
    }

    public static void main(String[] args) {
        String arch = System.getProperty("os.arch");
        String ver = System.getProperty("java.version");
        ByteOrder order = ByteOrder.nativeOrder();
        System.out.println("Ps2Probe: os.arch=" + arch + " java.version=" + ver + " order=" + order);
        if (!"mipsel".equals(arch)) {
            throw new AssertionError("Expected os.arch=mipsel, got " + arch);
        }
        if (ver == null || !ver.startsWith("25")) {
            throw new AssertionError("Expected java.version 25.*, got " + ver);
        }
        if (order != ByteOrder.LITTLE_ENDIAN) {
            throw new AssertionError("Expected LITTLE_ENDIAN, got " + order);
        }

        // 1. Hot 64-bit integer loop (forces Tier-1/Tier-2 MIPS32 JIT compilation & execution)
        long expectedLong = hotLongLoop(500);
        for (int r = 0; r < 60; r++) {
            long got = hotLongLoop(500);
            if (got != expectedLong) {
                throw new AssertionError("hotLongLoop mismatch at r=" + r + ": " + got + " != " + expectedLong);
            }
        }

        // 2. Pure soft-float f32/f64 loop + IEEE-754 edge cases
        double expectedFp = hotSoftFloatLoop(500);
        for (int r = 0; r < 60; r++) {
            double got = hotSoftFloatLoop(500);
            if (Double.doubleToRawLongBits(got) != Double.doubleToRawLongBits(expectedFp)) {
                throw new AssertionError("hotSoftFloatLoop mismatch at r=" + r + ": " + got + " != " + expectedFp);
            }
        }
        for (int r = 0; r < 5000; r++) {
            int m = testFloatEdgeCases(Double.NaN, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY, Float.NaN);
            if (m != 2047) {
                throw new AssertionError("Float edge case mask=" + m + " != 2047");
            }
        }

        // 3. Unaligned byte[] LE peepholes (offsets 0, 1, 2, 3, 5, 7, 13 -> tests MIPS lwl/lwr/swl/swr!)
        Ps2Probe p = new Ps2Probe();
        int[] offsets = { 0, 1, 2, 3, 5, 7, 13, 255, 1023, 4091 };
        for (int iter = 0; iter < 5000; iter++) {
            int off = offsets[iter % offsets.length];
            int val = 0xDEADBEEF ^ (iter * 0x01010101);
            p.setDoubleWord(off, val);
            int got = p.getDoubleWord(off);
            if (got != val) {
                throw new AssertionError("Unaligned get/setDoubleWord mismatch off=" + off + " got=0x"
                    + Integer.toHexString(got) + " want=0x" + Integer.toHexString(val));
            }
            int wval = (iter * 257) & 0xFFFF;
            p.setWord(off + 1, wval);
            int wgot = p.getWord(off + 1);
            if (wgot != wval) {
                throw new AssertionError("Unaligned get/setWord mismatch off=" + (off + 1));
            }
        }

        // 4. Unaligned String.equals, String.substring, System.arraycopy (verifies zero SIGBUS!)
        byte[] src = new byte[128];
        byte[] dst = new byte[128];
        for (int i = 0; i < src.length; i++) src[i] = (byte) (i * 3 + 7);
        for (int iter = 0; iter < 4000; iter++) {
            int sp = iter & 7;
            int dp = (iter + 3) & 7;
            int len = 1 + (iter % 45);
            System.arraycopy(src, sp, dst, dp, len);
            for (int k = 0; k < len; k++) {
                if (dst[dp + k] != src[sp + k]) {
                    throw new AssertionError("arraycopy mismatch sp=" + sp + " dp=" + dp + " len=" + len);
                }
            }
            String s = "PlayStation2R5900DOOM".substring(iter % 7, 12 + (iter % 8));
            if (s.equals("bogus") || !s.equals(new String(s.toCharArray()))) {
                throw new AssertionError("String substring/equals mismatch");
            }
        }

        // 5. Thin locks & 32-bit/64-bit atomics (ll/sc + portable_atomic::AtomicU64)
        AtomicInteger ai = new AtomicInteger(0);
        AtomicLong al = new AtomicLong(0x1_0000_0000L);
        int sc = 0;
        for (int i = 0; i < 4000; i++) {
            sc = syncInc(sc);
            ai.addAndGet(3);
            al.addAndGet(0x0001_0000_0001L);
        }
        if (sc != 4000 || ai.get() != 12000 || al.get() != 0x1_0000_0000L + 4000L * 0x0001_0000_0001L) {
            throw new AssertionError("Sync/atomic mismatch");
        }

        // 6. Allocation + GC stress
        long allocSum = 0;
        for (int i = 0; i < 2000; i++) {
            byte[] tmp = new byte[1024];
            tmp[i & 1023] = (byte) i;
            allocSum += tmp[i & 1023];
        }

        System.out.println("Ps2Probe: ALL PASSED (long=" + Long.toHexString(expectedLong)
            + " fp=" + String.format("%.4f", expectedFp) + " allocSum=" + allocSum + ")");
    }
}
