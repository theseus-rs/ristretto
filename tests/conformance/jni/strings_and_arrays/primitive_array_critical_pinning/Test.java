import java.util.Arrays;

public class Test {
    static {
        System.loadLibrary("jni_crit_pin");
    }

    private static native void mutateAllEightCritical(
            boolean[] bz, byte[] bb, char[] bc, short[] bs,
            int[] bi, long[] bj, float[] bf, double[] bd);
    private static native long nestedCriticalPins(byte[] a, int[] b, boolean fifoRelease);
    private static native boolean criticalReleaseModes(int[] commitThenAbort, int[] abortOnly);
    private static native boolean emptyArrayCritical(int[] empty);

    public static void main(String[] args) {
        boolean[] bz = { true, false };
        byte[] bb = { 10, -2 };
        char[] bc = { 'A', 'B' };
        short[] bs = { -11, 22 };
        int[] bi = { 5, 100 };
        long[] bj = { 0x1122334455667788L, 100L };
        float[] bf = { 1.5f, -3.25f };
        double[] bd = { 2.5, -1.75 };

        mutateAllEightCritical(bz, bb, bc, bs, bi, bj, bf, bd);
        System.out.println("Z:" + Arrays.toString(bz));
        System.out.println("B:" + Arrays.toString(bb));
        System.out.println("C:" + Arrays.toString(bc));
        System.out.println("S:" + Arrays.toString(bs));
        System.out.println("I:" + Arrays.toString(bi));
        System.out.println("J:" + Arrays.toString(bj));
        System.out.println("F:" + Arrays.toString(bf));
        System.out.println("D:" + Arrays.toString(bd));

        byte[] na = { 1, 2, 3, 4 };
        int[] nb = { 10, 20, 30, 40 };
        long sumLifo = nestedCriticalPins(na, nb, false);
        System.out.println("LIFO:" + sumLifo + "|" + Arrays.toString(na) + "|" + Arrays.toString(nb));
        long sumFifo = nestedCriticalPins(na, nb, true);
        System.out.println("FIFO:" + sumFifo + "|" + Arrays.toString(na) + "|" + Arrays.toString(nb));

        int[] cta = { 1, 2, 3 };
        int[] abo = { 10, 20, 30 };
        boolean isCopy = criticalReleaseModes(cta, abo);
        System.out.println("CTA_0:" + cta[0] + "|CTA_2:" + cta[2]);
        System.out.println("CTA_1_VALID:" + (isCopy ? (cta[1] == 2) : (cta[1] == 888)));
        System.out.println("ABORT_VALID:" + (isCopy ? (abo[0] == 10) : (abo[0] == 999)));

        int[] empty = new int[0];
        System.out.println("EMPTY_NONNULL:" + emptyArrayCritical(empty));
    }
}
