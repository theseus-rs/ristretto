import java.util.Arrays;

public class Test {
    static {
        System.loadLibrary("jni_obj_arr");
    }

    private static native Object[] makeArray(Class<?> elemClass, int len, Object init);
    private static native String[][] make2DStringArray();
    private static native void setElement(Object[] arr, int idx, Object val);
    private static native Object getElement(Object[] arr, int idx);

    public static void main(String[] args) {
        // Null and non-null initializers, zero length
        Object[] nullInit = makeArray(String.class, 3, null);
        System.out.println("NULL_INIT:" + nullInit.getClass().getName() + ":" + Arrays.toString(nullInit));

        Object[] valInit = makeArray(String.class, 3, "seed");
        System.out.println("VAL_INIT:" + Arrays.toString(valInit));

        Object[] zeroArr = makeArray(Integer.class, 0, null);
        System.out.println("ZERO:" + zeroArr.getClass().getName() + ":" + zeroArr.length);

        try {
            makeArray(String.class, -1, null);
            System.out.println("NEG:UNEXPECTED_OK");
        } catch (NegativeArraySizeException e) {
            System.out.println("NEG:NASE");
        }

        // 2D nested array
        String[][] grid = make2DStringArray();
        System.out.println("GRID:" + Arrays.deepToString(grid));

        // Subtype covariance on Number[]
        Number[] nums = (Number[]) makeArray(Number.class, 3, Integer.valueOf(7));
        setElement(nums, 1, Double.valueOf(2.5));
        setElement(nums, 2, null);
        try {
            setElement(nums, 0, "not-a-number");
            System.out.println("NUM_BAD:UNEXPECTED_OK");
        } catch (ArrayStoreException e) {
            System.out.println("NUM_BAD:ASE");
        }
        System.out.println("NUMS_AFTER:" + Arrays.toString(nums));

        // Interface covariance on CharSequence[]
        CharSequence[] seqs = (CharSequence[]) makeArray(CharSequence.class, 3, null);
        setElement(seqs, 0, "alpha");
        setElement(seqs, 1, new StringBuilder("beta"));
        setElement(seqs, 2, null);
        try {
            setElement(seqs, 1, new Object());
            System.out.println("SEQ_BAD:UNEXPECTED_OK");
        } catch (ArrayStoreException e) {
            System.out.println("SEQ_BAD:ASE");
        }
        System.out.println("SEQS_AFTER:" + seqs[0] + "," + seqs[1] + "," + seqs[2]);

        // Bounds on get/set
        int[] badIdx = { -1, 3, Integer.MAX_VALUE };
        for (int idx : badIdx) {
            try {
                getElement(nums, idx);
                System.out.println("GET_" + idx + ":OK");
            } catch (ArrayIndexOutOfBoundsException e) {
                System.out.println("GET_" + idx + ":AIOOBE");
            }
            try {
                setElement(nums, idx, Integer.valueOf(1));
                System.out.println("SET_" + idx + ":OK");
            } catch (ArrayIndexOutOfBoundsException e) {
                System.out.println("SET_" + idx + ":AIOOBE");
            }
        }
    }
}
