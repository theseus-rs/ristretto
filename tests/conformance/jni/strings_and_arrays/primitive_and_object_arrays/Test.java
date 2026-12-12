import java.util.Arrays;

public class Test {
    static {
        System.loadLibrary("jni_arrays");
    }

    private static native String[] buildStringArray(int len, String initVal);
    private static native void tryBadArrayStore(Object[] arr, Object badElem);
    private static native void tryBadArrayIndex(Object[] arr, int idx);

    private static native boolean[] testBooleanArray(boolean[] in);
    private static native byte[] testByteArray(byte[] in);
    private static native char[] testCharArray(char[] in);
    private static native short[] testShortArray(short[] in);
    private static native int[] testIntArray(int[] in);
    private static native long[] testLongArray(long[] in);
    private static native float[] testFloatArray(float[] in);
    private static native double[] testDoubleArray(double[] in);

    private static native boolean testReleaseModes(int[] commitArr, int[] abortArr, int[] commitThenAbortArr);
    private static native void testPrimitiveCritical(int[] arr);
    private static native void testBadRegionBounds(int[] arr, int start, int len);

    public static void main(String[] args) {
        String[] sa = buildStringArray(4, "init");
        System.out.println("OBJ_ARR:" + Arrays.toString(sa));
        try {
            tryBadArrayStore(sa, Integer.valueOf(123));
            System.out.println("STORE:UNEXPECTED_OK");
        } catch (ArrayStoreException e) {
            System.out.println("STORE:ASE");
        }
        try {
            tryBadArrayIndex(sa, 9);
            System.out.println("IDX:UNEXPECTED_OK");
        } catch (ArrayIndexOutOfBoundsException e) {
            System.out.println("IDX:AIOOBE");
        }

        boolean[] bz = new boolean[] { true, false, true };
        boolean[] bzOut = testBooleanArray(bz);
        System.out.println("Z:" + Arrays.toString(bz) + "|" + Arrays.toString(bzOut));

        byte[] bb = new byte[] { -10, 0, 25 };
        byte[] bbOut = testByteArray(bb);
        System.out.println("B:" + Arrays.toString(bb) + "|" + Arrays.toString(bbOut));

        char[] bc = new char[] { 'A', 'B', 'C' };
        char[] bcOut = testCharArray(bc);
        System.out.println("C:" + Arrays.toString(bc) + "|" + Arrays.toString(bcOut));

        short[] bs = new short[] { -100, 200, 300 };
        short[] bsOut = testShortArray(bs);
        System.out.println("S:" + Arrays.toString(bs) + "|" + Arrays.toString(bsOut));

        int[] bi = new int[] { 10, 20, 30 };
        int[] biOut = testIntArray(bi);
        System.out.println("I:" + Arrays.toString(bi) + "|" + Arrays.toString(biOut));

        long[] bj = new long[] { 1000L, -2000L, 3000L };
        long[] bjOut = testLongArray(bj);
        System.out.println("J:" + Arrays.toString(bj) + "|" + Arrays.toString(bjOut));

        float[] bf = new float[] { 1.5f, -2.5f, 3.0f };
        float[] bfOut = testFloatArray(bf);
        System.out.println("F:" + Arrays.toString(bf) + "|" + Arrays.toString(bfOut));

        double[] bd = new double[] { 0.5, -1.25, 4.75 };
        double[] bdOut = testDoubleArray(bd);
        System.out.println("D:" + Arrays.toString(bd) + "|" + Arrays.toString(bdOut));

        int[] commitArr = new int[] { 1, 2, 3 };
        int[] abortArr = new int[] { 10, 20, 30 };
        int[] commitThenAbortArr = new int[] { 100, 200, 300 };
        boolean abortIsCopy = testReleaseModes(commitArr, abortArr, commitThenAbortArr);
        System.out.println("MODE_0:" + Arrays.toString(commitArr));
        System.out.println("MODE_ABORT_CHECK:" + (abortIsCopy ? (abortArr[0] == 10) : (abortArr[0] == 999)));
        System.out.println("MODE_COMMIT_THEN_ABORT:" + Arrays.toString(commitThenAbortArr));

        int[] crit = new int[] { 5, 6, 7, 8 };
        testPrimitiveCritical(crit);
        System.out.println("CRIT:" + Arrays.toString(crit));

        try {
            testBadRegionBounds(crit, 2, 5);
            System.out.println("REGION_OOB:UNEXPECTED_OK");
        } catch (ArrayIndexOutOfBoundsException e) {
            System.out.println("REGION_OOB:AIOOBE");
        }
    }
}
