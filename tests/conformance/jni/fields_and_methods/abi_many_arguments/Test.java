public class Test {
    static {
        System.loadLibrary("jni_abi");
    }

    public static String javaReceiver(
        boolean z, byte b, char c, short s, int i, long j, float f, double d,
        String s1, int i2, double d2, long j2, float f2, String s2
    ) {
        return z + "|" + b + "|" + c + "|" + s + "|" + i + "|" + j + "|" + f + "|" + d
            + "|" + s1 + "|" + i2 + "|" + d2 + "|" + j2 + "|" + f2 + "|" + s2;
    }

    private static native String nativeManyArgs(
        boolean z, byte b, char c, short s, int i, long j, float f, double d,
        String s1, int i2, double d2, long j2, float f2, String s2
    );

    private static native String callbackManyArgs(
        boolean z, byte b, char c, short s, int i, long j, float f, double d,
        String s1, int i2, double d2, long j2, float f2, String s2
    );

    public static void main(String[] args) {
        System.out.println("NATIVE:" + nativeManyArgs(
            true, (byte) -12, 'K', (short) 3456, -78901, 12345678901234L,
            1.25f, -3.5, "alpha", 999, 7.75, -987654321098L, -4.5f, "omega"
        ));
        System.out.println("CALLBACK:" + callbackManyArgs(
            false, (byte) 44, 'X', (short) -2048, 54321, -111222333444L,
            6.5f, 8.25, "first", -321, -9.5, 444555666777L, 0.75f, "last"
        ));
    }
}
