import java.util.Arrays;
import jdk.incubator.vector.ByteVector;
import jdk.incubator.vector.DoubleVector;
import jdk.incubator.vector.FloatVector;
import jdk.incubator.vector.IntVector;
import jdk.incubator.vector.LongVector;
import jdk.incubator.vector.ShortVector;
import jdk.incubator.vector.VectorOperators;
import jdk.incubator.vector.VectorShape;
import jdk.incubator.vector.VectorSpecies;

public class Test {
    public static void main(String[] args) {
        // Machine-independent shape invariants (portable across 128/256/512-bit hosts)
        VectorShape pref = VectorShape.preferredShape();
        int prefBits = pref.vectorBitSize();
        System.out.println("pref_valid=" + (prefBits >= 64 && prefBits <= 512 && Integer.bitCount(prefBits) == 1));
        System.out.println("pref_match=" + (IntVector.SPECIES_PREFERRED.vectorShape() == pref));
        int bound = IntVector.SPECIES_PREFERRED.loopBound(100);
        System.out.println("pref_bound_ok=" + (bound <= 100 && bound % IntVector.SPECIES_PREFERRED.length() == 0));
        System.out.println("shapes=" + VectorShape.S_64_BIT.vectorBitSize() + ","
                + VectorShape.S_128_BIT.vectorBitSize() + ","
                + VectorShape.S_256_BIT.vectorBitSize() + ","
                + VectorShape.S_512_BIT.vectorBitSize());

        // ByteVector 128-bit
        byte[] ba = new byte[16];
        byte[] bb = new byte[16];
        for (int i = 0; i < 16; i++) {
            ba[i] = (byte) (i * 5 - 30);
            bb[i] = (byte) (i * 3 + 7);
        }
        ByteVector bv1 = ByteVector.fromArray(ByteVector.SPECIES_128, ba, 0);
        ByteVector bv2 = ByteVector.fromArray(ByteVector.SPECIES_128, bb, 0);
        byte[] bout = new byte[16];
        bv1.add(bv2).sub(ByteVector.broadcast(ByteVector.SPECIES_128, (byte) 3)).mul(bv2).intoArray(bout, 0);
        System.out.println("byte_arith=" + Arrays.toString(bout));
        bv1.min(bv2).max(bv1.neg().abs()).intoArray(bout, 0);
        System.out.println("byte_minmax=" + Arrays.toString(bout));
        bv1.and(bv2).or(bv1.lanewise(VectorOperators.XOR, bv2)).lanewise(VectorOperators.LSHL, 2)
                .lanewise(VectorOperators.ASHR, 1).lanewise(VectorOperators.LSHR, 1).intoArray(bout, 0);
        System.out.println("byte_bit=" + Arrays.toString(bout));

        // ShortVector 128-bit
        short[] sa = { -32768, -100, -1, 0, 1, 42, 1000, 32767 };
        short[] sb = { 3, 7, -5, 11, 13, -17, 19, 2 };
        ShortVector sv1 = ShortVector.fromArray(ShortVector.SPECIES_128, sa, 0);
        ShortVector sv2 = ShortVector.fromArray(ShortVector.SPECIES_128, sb, 0);
        short[] sout = new short[8];
        sv1.add(sv2).mul(sv2).sub(sv1.abs()).intoArray(sout, 0);
        System.out.println("short_arith=" + Arrays.toString(sout));
        sv1.min(sv2).and(sv2).or(sv1.lanewise(VectorOperators.XOR, sv2)).intoArray(sout, 0);
        System.out.println("short_bit=" + Arrays.toString(sout));

        // IntVector 128-bit + hot loop exercising Tier 2 inline SIMD + TLAB refills
        int n = 1024;
        int[] ia = new int[n];
        int[] ib = new int[n];
        int[] ic = new int[n];
        for (int i = 0; i < n; i++) {
            ia[i] = i * 3 - 500;
            ib[i] = (i % 17) - 8;
        }
        runIntLoop(IntVector.SPECIES_128, ia, ib, ic);
        long checksum = 0;
        for (int v : ic) {
            checksum = checksum * 31 + v;
        }
        System.out.println("int_loop_checksum=" + checksum);

        // LongVector 128-bit
        long[] la = { Long.MIN_VALUE, 0x1234_5678_9ABC_DEF0L };
        long[] lb = { 5L, -7L };
        LongVector lv1 = LongVector.fromArray(LongVector.SPECIES_128, la, 0);
        LongVector lv2 = LongVector.fromArray(LongVector.SPECIES_128, lb, 0);
        long[] lout = new long[2];
        lv1.add(lv2).sub(lv1.neg()).mul(lv2).min(lv1.max(lv2)).intoArray(lout, 0);
        System.out.println("long_arith=" + Arrays.toString(lout));
        lv1.lanewise(VectorOperators.LSHL, 5).lanewise(VectorOperators.LSHR, 3)
                .lanewise(VectorOperators.ASHR, 2).intoArray(lout, 0);
        System.out.println("long_shift=" + Arrays.toString(lout));

        // FloatVector 128-bit (including -0.0, NaN, fma, sqrt, div)
        float[] fa = { -0.0f, 4.0f, Float.NaN, -9.0f };
        float[] fb = { 0.0f, 2.0f, 3.0f, 3.0f };
        float[] fc = { 1.5f, -0.5f, 2.0f, 10.0f };
        FloatVector fv1 = FloatVector.fromArray(FloatVector.SPECIES_128, fa, 0);
        FloatVector fv2 = FloatVector.fromArray(FloatVector.SPECIES_128, fb, 0);
        FloatVector fv3 = FloatVector.fromArray(FloatVector.SPECIES_128, fc, 0);
        float[] fout = new float[4];
        fv1.min(fv2).intoArray(fout, 0);
        System.out.println("float_min_bits=" + Float.floatToRawIntBits(fout[0]) + ","
                + Float.floatToRawIntBits(fout[1]) + "," + Float.isNaN(fout[2]) + "," + fout[3]);
        fv1.max(fv2).intoArray(fout, 0);
        System.out.println("float_max_bits=" + Float.floatToRawIntBits(fout[0]) + ","
                + Float.floatToRawIntBits(fout[1]) + "," + Float.isNaN(fout[2]) + "," + fout[3]);
        fv1.abs().sqrt().fma(fv2, fv3).div(FloatVector.broadcast(FloatVector.SPECIES_128, 2.0f)).intoArray(fout, 0);
        System.out.println("float_fma=" + fout[0] + "," + fout[1] + "," + Float.isNaN(fout[2]) + "," + fout[3]);

        // DoubleVector 128-bit + hot loop
        double[] da = new double[256];
        double[] db = new double[256];
        double[] dc = new double[256];
        for (int i = 0; i < 256; i++) {
            da[i] = (i + 1) * 0.25;
            db[i] = (i % 9 + 1) * 0.5;
        }
        runDoubleLoop(DoubleVector.SPECIES_128, da, db, dc);
        System.out.println("double_loop=" + dc[0] + "," + dc[17] + "," + dc[255]);

        // Non-128-bit shapes fallback cleanly (64-bit & 256-bit)
        int[] small = { 10, 20 };
        int[] smallOut = new int[2];
        IntVector.fromArray(IntVector.SPECIES_64, small, 0)
                .add(IntVector.broadcast(IntVector.SPECIES_64, 5))
                .intoArray(smallOut, 0);
        System.out.println("shape64=" + Arrays.toString(smallOut));

        int[] wide = { 1, 2, 3, 4, 5, 6, 7, 8 };
        int[] wideOut = new int[8];
        IntVector.fromArray(IntVector.SPECIES_256, wide, 0)
                .mul(IntVector.broadcast(IntVector.SPECIES_256, 3))
                .intoArray(wideOut, 0);
        System.out.println("shape256=" + Arrays.toString(wideOut));
    }

    static void runIntLoop(VectorSpecies<Integer> species, int[] a, int[] b, int[] c) {
        int step = species.length();
        IntVector ones = IntVector.broadcast(species, 1);
        for (int iter = 0; iter < 4; iter++) {
            for (int i = 0; i < a.length; i += step) {
                IntVector va = IntVector.fromArray(species, a, i);
                IntVector vb = IntVector.fromArray(species, b, i);
                IntVector vr = va.add(vb).mul(vb.add(ones)).sub(va.min(vb)).max(va.neg().abs());
                vr.intoArray(c, i);
            }
        }
    }

    static void runDoubleLoop(VectorSpecies<Double> species, double[] a, double[] b, double[] c) {
        int step = species.length();
        DoubleVector two = DoubleVector.broadcast(species, 2.0);
        for (int iter = 0; iter < 4; iter++) {
            for (int i = 0; i < a.length; i += step) {
                DoubleVector va = DoubleVector.fromArray(species, a, i);
                DoubleVector vb = DoubleVector.fromArray(species, b, i);
                DoubleVector vr = va.fma(vb, two).sqrt().div(two);
                vr.intoArray(c, i);
            }
        }
    }
}
