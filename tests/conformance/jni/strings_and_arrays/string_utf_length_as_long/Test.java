public class Test {
    static {
        System.loadLibrary("jni_utf_long");
    }

    private static native long utfLenLong(String s);
    private static native int utfLenInt(String s);

    public static void main(String[] args) {
        String[] samples = new String[] {
            "",
            "ASCII-123",
            "caf\u00e9",
            "\u4e2d\u6587",
            "a\u0000b",
            "\uD83D\uDE00"
        };
        for (int i = 0; i < samples.length; i++) {
            long l = utfLenLong(samples[i]);
            int n = utfLenInt(samples[i]);
            System.out.println("L" + i + ":" + l + ":match=" + (l == n));
        }
    }
}
