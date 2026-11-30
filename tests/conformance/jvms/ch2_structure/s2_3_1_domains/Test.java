public class Test {
    public static void main(String[] args) {
        if (Byte.MIN_VALUE != -128 || Byte.MAX_VALUE != 127) throw new AssertionError("byte");
        if (Short.MIN_VALUE != -32768 || Short.MAX_VALUE != 32767) throw new AssertionError("short");
        if ((int) Character.MIN_VALUE != 0 || (int) Character.MAX_VALUE != 65535) throw new AssertionError("char");
        if (Long.MAX_VALUE + 1L != Long.MIN_VALUE || Long.MIN_VALUE - 1L != Long.MAX_VALUE) throw new AssertionError("long");
        System.out.println("JVMS.2.3.1.DOMAINS passed");
    }
}
