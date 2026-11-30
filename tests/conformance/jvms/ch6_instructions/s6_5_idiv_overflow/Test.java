public class Test {
    public static void main(String[] args) {
        int min = Integer.MIN_VALUE;
        int neg1 = -1;
        if (min / neg1 != Integer.MIN_VALUE) throw new AssertionError("MIN_VALUE / -1");
        System.out.println("JVMS.6.5.IDIV.OVERFLOW passed");
    }
}
