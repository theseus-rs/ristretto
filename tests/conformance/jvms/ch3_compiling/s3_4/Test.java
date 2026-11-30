public class Test {
    public static void main(String[] args) {
        int min = Integer.MIN_VALUE;
        int max = Integer.MAX_VALUE;
        if (min != -2147483648 || max != 2147483647) throw new AssertionError("int extrema");
        System.out.println("JVMS.3.4 passed");
    }
}
