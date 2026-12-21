import java.util.Arrays;

public class Test {
    static {
        System.loadLibrary("jni_str_crit");
    }

    private static native long criticalChecksum(String s);
    private static native boolean nestedStringCriticalEqual(String a, String b);
    private static native char[] copyRegionChars(String s, int start, int len);
    private static native byte[] copyRegionUtf(String s, int start, int len);
    private static native String newStringWithEmbeddedNul();
    private static native String newStringFromModifiedUtf8();

    private static long javaChecksum(String s) {
        long sum = 0;
        for (int i = 0; i < s.length(); i++) {
            sum = sum * 31 + s.charAt(i);
        }
        return sum;
    }

    private static String toHexCodeUnits(String s) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < s.length(); i++) {
            if (i > 0) sb.append(',');
            sb.append(Integer.toHexString(s.charAt(i)));
        }
        return sb.toString();
    }

    public static void main(String[] args) {
        String[] samples = {
            "",
            "hello",
            "caf\u00e9",
            "A\u0000B\u4e2d",
            "emoji:\uD83D\uDE00!"
        };
        for (int i = 0; i < samples.length; i++) {
            long nativeSum = criticalChecksum(samples[i]);
            long javaSum = javaChecksum(samples[i]);
            System.out.println("CRIT_" + i + ":" + (nativeSum == javaSum) + ":" + nativeSum);
        }

        String a = new String("A\u0000\u4e2d\uD83D\uDE00");
        String b = new String(a.toCharArray());
        String c = "A\u0000\u4e2d\uD83D\uDE01";
        System.out.println("NESTED_EQ:" + nestedStringCriticalEqual(a, b) + "," + nestedStringCriticalEqual(a, c));

        // Zero-length regions at start, middle, end
        System.out.println("REG0:" + copyRegionChars(a, 0, 0).length
                + "," + copyRegionChars(a, 2, 0).length
                + "," + copyRegionChars(a, a.length(), 0).length);
        System.out.println("REG_MID:" + Arrays.toString(copyRegionChars("abcdef", 2, 3)));
        System.out.println("UTF_REG:" + Arrays.toString(copyRegionUtf("A\u0000\u4e2d", 0, 3)));
        System.out.println("UTF_ZERO:" + copyRegionUtf("abc", 3, 0).length);

        // Out-of-bounds region checks
        int[][] badRanges = { { -1, 1 }, { 0, -1 }, { 4, 2 }, { 5, 0 } };
        for (int i = 0; i < badRanges.length; i++) {
            try {
                copyRegionChars("abcd", badRanges[i][0], badRanges[i][1]);
                System.out.println("OOB_CHAR_" + i + ":OK");
            } catch (StringIndexOutOfBoundsException e) {
                System.out.println("OOB_CHAR_" + i + ":SIOOBE");
            }
            try {
                copyRegionUtf("abcd", badRanges[i][0], badRanges[i][1]);
                System.out.println("OOB_UTF_" + i + ":OK");
            } catch (StringIndexOutOfBoundsException e) {
                System.out.println("OOB_UTF_" + i + ":SIOOBE");
            }
        }

        String fromUtf16 = newStringWithEmbeddedNul();
        System.out.println("NEW_STR:" + fromUtf16.length() + ":" + toHexCodeUnits(fromUtf16));
        String fromMutf8 = newStringFromModifiedUtf8();
        System.out.println("NEW_MUTF8:" + fromMutf8.length() + ":" + toHexCodeUnits(fromMutf8));
    }
}
