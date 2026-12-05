import jdk.incubator.vector.ByteVector;
import jdk.incubator.vector.DoubleVector;
import jdk.incubator.vector.FloatVector;
import jdk.incubator.vector.IntVector;
import jdk.incubator.vector.LongVector;
import jdk.incubator.vector.ShortVector;
import jdk.incubator.vector.VectorMask;
import jdk.incubator.vector.VectorOperators;
import jdk.incubator.vector.VectorSpecies;

public class Test {
    // Runs 128-bit vector allocations through Tier 2 inline SIMD + TLAB refills + GC cycles.
    public static long runIntSimdGcStress(int iters) {
        VectorSpecies<Integer> s = IntVector.SPECIES_128;
        int n = 1024;
        int[] a = new int[n];
        int[] b = new int[n];
        int[] c = new int[n];
        for (int i = 0; i < n; i++) {
            a[i] = i * 3 - 500;
            b[i] = (i % 17) - 8;
        }
        IntVector ones = IntVector.broadcast(s, 1);
        for (int iter = 0; iter < iters; iter++) {
            for (int i = 0; i < n; i += 4) {
                IntVector va = IntVector.fromArray(s, a, i);
                IntVector vb = IntVector.fromArray(s, b, i);
                IntVector vr = va.add(vb).mul(vb.add(ones)).sub(va.min(vb)).max(va.neg().abs());
                vr.intoArray(c, i);
            }
        }
        long sum = 0;
        for (int i = 0; i < n; i++) {
            sum = sum * 31 + c[i];
        }
        return sum;
    }

    // Exercises all 6 lane types, FMA, sqrt, div, shifts, reductions, compare, mask test, blend, extract/insert.
    public static long runAllLaneTypesAndOps() {
        long acc = 0;

        // Byte 128-bit (tests x64 widen-mul & aarch64 native mul)
        byte[] ba = new byte[16];
        byte[] bb = new byte[16];
        byte[] bc = new byte[16];
        for (int i = 0; i < 16; i++) {
            ba[i] = (byte) (i * 5 - 30);
            bb[i] = (byte) (i * 3 + 7);
        }
        for (int r = 0; r < 20; r++) {
            ByteVector v1 = ByteVector.fromArray(ByteVector.SPECIES_128, ba, 0);
            ByteVector v2 = ByteVector.fromArray(ByteVector.SPECIES_128, bb, 0);
            ByteVector vr = v1.add(v2).mul(v2).sub(v1.abs()).min(v2.max(v1));
            vr.and(v2).or(v1.lanewise(VectorOperators.XOR, v2))
                    .lanewise(VectorOperators.LSHL, 2)
                    .lanewise(VectorOperators.ASHR, 1)
                    .intoArray(bc, 0);
            acc += vr.reduceLanes(VectorOperators.ADD);
            acc += vr.withLane(3, (byte) 42).lane(3);
            VectorMask<Byte> m = v1.compare(VectorOperators.LT, v2);
            if (m.anyTrue()) acc += 1;
            if (m.allTrue()) acc += 2;
            acc += v1.blend(v2, m).lane(0);
        }

        // Short 128-bit
        short[] sa = { -32768, -100, -1, 0, 1, 42, 1000, 32767 };
        short[] sb = { 3, 7, -5, 11, 13, -17, 19, 2 };
        short[] sc = new short[8];
        for (int r = 0; r < 20; r++) {
            ShortVector v1 = ShortVector.fromArray(ShortVector.SPECIES_128, sa, 0);
            ShortVector v2 = ShortVector.fromArray(ShortVector.SPECIES_128, sb, 0);
            ShortVector vr = v1.add(v2).mul(v2).sub(v1.neg()).min(v2).max(v1);
            vr.intoArray(sc, 0);
            acc += vr.reduceLanes(VectorOperators.ADD);
            VectorMask<Short> m = v1.compare(VectorOperators.GT, v2);
            acc += v1.blend(v2, m).lane(7);
        }

        // Long 128-bit
        long[] la = { -100000L, 123456789L };
        long[] lb = { 7L, -13L };
        long[] lc = new long[2];
        for (int r = 0; r < 20; r++) {
            LongVector v1 = LongVector.fromArray(LongVector.SPECIES_128, la, 0);
            LongVector v2 = LongVector.fromArray(LongVector.SPECIES_128, lb, 0);
            LongVector vr = v1.add(v2).mul(v2).and(v1.or(v2)).lanewise(VectorOperators.LSHR, 3);
            vr.intoArray(lc, 0);
            acc += vr.reduceLanes(VectorOperators.XOR);
            VectorMask<Long> m = v1.compare(VectorOperators.NE, v2);
            if (m.allTrue()) acc += 5;
        }

        // Float 128-bit (FMA, sqrt, div, min/max, compare, blend)
        float[] fa = { 1.0f, 4.0f, 9.0f, 16.0f };
        float[] fb = { 2.0f, 3.0f, 4.0f, 5.0f };
        float[] fc = { 0.5f, 1.5f, 2.5f, 3.5f };
        float[] fout = new float[4];
        for (int r = 0; r < 20; r++) {
            FloatVector v1 = FloatVector.fromArray(FloatVector.SPECIES_128, fa, 0);
            FloatVector v2 = FloatVector.fromArray(FloatVector.SPECIES_128, fb, 0);
            FloatVector v3 = FloatVector.fromArray(FloatVector.SPECIES_128, fc, 0);
            FloatVector vr = v1.sqrt().fma(v2, v3).div(FloatVector.broadcast(FloatVector.SPECIES_128, 2.0f));
            vr.intoArray(fout, 0);
            acc += Float.floatToRawIntBits(vr.reduceLanes(VectorOperators.ADD));
            VectorMask<Float> m = vr.compare(VectorOperators.GE, v2);
            acc += Float.floatToRawIntBits(vr.blend(v3, m).lane(1));
        }

        // Double 128-bit
        double[] da = { 2.25, 6.25 };
        double[] db = { 1.5, 2.5 };
        double[] dc = { 0.25, 0.75 };
        double[] dout = new double[2];
        for (int r = 0; r < 20; r++) {
            DoubleVector v1 = DoubleVector.fromArray(DoubleVector.SPECIES_128, da, 0);
            DoubleVector v2 = DoubleVector.fromArray(DoubleVector.SPECIES_128, db, 0);
            DoubleVector v3 = DoubleVector.fromArray(DoubleVector.SPECIES_128, dc, 0);
            DoubleVector vr = v1.sqrt().fma(v2, v3).min(v2.max(v3)).div(v2);
            vr.intoArray(dout, 0);
            acc ^= Double.doubleToRawLongBits(vr.reduceLanes(VectorOperators.MUL));
            VectorMask<Double> m = v1.compare(VectorOperators.LE, v2);
            if (m.anyTrue()) acc += 7;
        }

        for (int i = 0; i < 16; i++) acc += bc[i];
        for (int i = 0; i < 8; i++) acc += sc[i];
        acc += lc[0] + lc[1];
        return acc;
    }
}
