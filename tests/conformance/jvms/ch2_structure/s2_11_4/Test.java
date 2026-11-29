public class Test {
    public static void main(String[] args) {
        long x = 0x1_0000_002AL;
        if ((int) x != 42) throw new AssertionError("l2i low 32 bits");
        System.out.println("JVMS.2.11.4 passed");
    }
}
