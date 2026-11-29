public class Test {
    public static void main(String[] args) {
        int sum = 0;
        for (int i = 0; i < 10; i++) sum += i;
        if (sum != 45) throw new AssertionError("loop sum: " + sum);
        System.out.println("JVMS.3.2 passed");
    }
}
