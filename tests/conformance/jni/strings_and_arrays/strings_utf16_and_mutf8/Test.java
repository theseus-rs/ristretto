public class Test {
    static {
        System.loadLibrary("jni_strings");
    }

    private static native String roundTripUtf16(String s);
    private static native String roundTripMutf8(String s);
    private static native String inspectLengthsAndRegions(String s);
    private static native String readCritical(String s);
    private static native void badUtf16Region(String s, int start, int len);
    private static native void badUtf8Region(String s, int start, int len);

    private static String toHexUnits(String s) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < s.length(); i++) {
            if (i > 0) sb.append(',');
            sb.append(Integer.toHexString(s.charAt(i)));
        }
        return sb.toString();
    }

    public static void main(String[] args) {
        String[] samples = new String[] {
            "",
            "Hello, JNI!",
            "caf\u00e9-\u00df",
            "\u03a9-\u4e2d\u6587",
            "a\u0000b",
            "hi-\uD83D\uDE00-end"
        };
        for (int i = 0; i < samples.length; i++) {
            String s = samples[i];
            String r16 = roundTripUtf16(s);
            String r8 = roundTripMutf8(s);
            String rc = readCritical(s);
            System.out.println(
                "S" + i + ":eq16=" + s.equals(r16)
                    + ":eq8=" + s.equals(r8)
                    + ":eqCrit=" + s.equals(rc)
                    + ":hex=" + toHexUnits(r8)
                    + ":info=" + inspectLengthsAndRegions(s)
            );
        }

        try {
            badUtf16Region("abc", 2, 5);
            System.out.println("OOB16:UNEXPECTED_OK");
        } catch (StringIndexOutOfBoundsException e) {
            System.out.println("OOB16:SIOOBE");
        }
        try {
            badUtf8Region("abc", -1, 2);
            System.out.println("OOB8:UNEXPECTED_OK");
        } catch (StringIndexOutOfBoundsException e) {
            System.out.println("OOB8:SIOOBE");
        }
    }
}
