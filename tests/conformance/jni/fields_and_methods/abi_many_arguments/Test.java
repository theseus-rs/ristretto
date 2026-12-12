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

    private static native byte retNegByte(byte v);
    private static native char retHighChar(char v);
    private static native short retNegShort(short v);
    private static native float retFloat(float v);
    private static native double retDouble(double v);

    private static native String nativeFpFirst(float f1, double d2, int i3, float f4);

    private static native String nativeSpilledFpAndNarrow(
        int g1, int g2, int g3, int g4, int g5, int g6,
        boolean sz, byte sb, char sc, short ss, int si, long sj,
        float f1, float f2, float f3, float f4, float f5, float f6,
        double d7, double d8, float f9, double d10, float f11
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
        System.out.println("RET:"
            + retNegByte((byte) -42) + "|"
            + (int) retHighChar('\uFFFE') + "|"
            + retNegShort((short) -12345) + "|"
            + retFloat(-3.25f) + "|"
            + retDouble(-99.875));
        System.out.println("FP_FIRST:" + nativeFpFirst(-1.25f, 42.125, 77, 9.5f));
        System.out.println("SPILL:" + nativeSpilledFpAndNarrow(
            1, 2, 3, 4, 5, 6,
            true, (byte) -77, '\uFFEE', (short) -1234, 987654, -9876543210L,
            0.5f, 1.0f, 1.5f, 2.0f, 2.5f, 3.0f,
            4.25, 5.25, 6.5f, -7.75, 8.25f
        ));
    }
}
