public class Test {
    public static void main(String[] args) {
        long min = Long.MIN_VALUE;
        long neg1 = -1L;
        if (min / neg1 != Long.MIN_VALUE) throw new AssertionError("Long.MIN_VALUE / -1");
        System.out.println("JVMS.6.5.LDIV.OVERFLOW passed");
    }
}
