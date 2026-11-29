public class Test {
    public static void main(String[] args) {
        int max = Integer.MAX_VALUE;
        int sum = max + 1;
        if (sum != Integer.MIN_VALUE) throw new AssertionError("overflow wrap: " + sum);
        int min = Integer.MIN_VALUE;
        if (min - 1 != Integer.MAX_VALUE) throw new AssertionError("underflow wrap");
        System.out.println("JVMS.2.3.1 passed");
    }
}
