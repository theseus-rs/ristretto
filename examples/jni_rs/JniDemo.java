public class JniDemo {
    public String label;
    public int count;

    public JniDemo(String label, int count) {
        this.label = label;
        this.count = count;
    }

    public int transform(int x) {
        return x * 3 + this.count;
    }

    public static String describeThread() {
        return Thread.currentThread().getName();
    }

    public static native String greet(String name);
    public static native int sumArray(int[] values);
    public static native int invokeCallback(JniDemo target, int value);
    public static native int throwIfNegative(int value);

    public static void main(String[] args) {
        if (args.length == 0) {
            throw new IllegalArgumentException("Expected native library path as args[0]");
        }
        System.load(args[0]);

        System.out.println("GREET:" + greet("Ristretto"));
        System.out.println("SUM:" + sumArray(new int[] { 2, 4, 6, 8, 10 }));

        JniDemo target = new JniDemo("callback", 7);
        System.out.println("CALLBACK:" + invokeCallback(target, 11));
        System.out.println("POSITIVE:" + throwIfNegative(21));

        try {
            throwIfNegative(-5);
            System.out.println("NEGATIVE:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("NEGATIVE:" + e.getMessage());
        }
    }
}
