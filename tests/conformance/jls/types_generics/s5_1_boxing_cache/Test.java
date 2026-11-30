public class Test {
    public static void main(String[] args) {
        for (int i = -128; i <= 127; i++) {
            if (Integer.valueOf(i) != Integer.valueOf(i)) throw new AssertionError("Integer cache " + i);
            if (Short.valueOf((short) i) != Short.valueOf((short) i)) throw new AssertionError("Short cache " + i);
            if (Byte.valueOf((byte) i) != Byte.valueOf((byte) i)) throw new AssertionError("Byte cache " + i);
        }
        for (int c = 0; c <= 127; c++) {
            if (Character.valueOf((char) c) != Character.valueOf((char) c)) throw new AssertionError("Char cache " + c);
        }
        if (Boolean.valueOf(true) != Boolean.TRUE || Boolean.valueOf(false) != Boolean.FALSE) throw new AssertionError("Boolean");
        System.out.println("JLS.5.1.BOXING_CACHE passed");
    }
}
