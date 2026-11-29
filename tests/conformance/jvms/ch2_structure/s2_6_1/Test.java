public class Test {
    static String mix(boolean z, byte b, short s, char c, int i, long l, float f, double d) {
        return z + ":" + b + ":" + s + ":" + (int) c + ":" + i + ":" + l + ":" + f + ":" + d;
    }
    public static void main(String[] args) {
        String out = mix(true, (byte) -5, (short) 300, 'Z', 42, 1L << 40, 1.5f, -2.25);
        if (!"true:-5:300:90:42:1099511627776:1.5:-2.25".equals(out)) {
            throw new AssertionError("mixed local slots: " + out);
        }
        System.out.println("JVMS.2.6.1 passed");
    }
}
