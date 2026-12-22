public class Test {
    public static void main(String[] args) {
        final int C = 120;
        byte b = C;
        short s = C;
        char ch = 65;
        b += 20; // implicit narrowing cast: (byte)(120 + 20) == -116
        Integer boxed = 42;
        int unboxed = boxed + 8;
        Object widened = b;
        boolean caughtNpe = false;
        try {
            Integer n = null;
            int boom = n + 1;
            System.out.println(boom);
        } catch (NullPointerException expected) {
            caughtNpe = true;
        }
        System.out.println("narrow=" + b + ":" + s + ":" + ch);
        System.out.println("box=" + unboxed + ":" + widened.getClass().getSimpleName());
        System.out.println("npe=" + caughtNpe);
    }
}
