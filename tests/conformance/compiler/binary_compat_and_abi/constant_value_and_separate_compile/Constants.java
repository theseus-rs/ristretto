public class Constants {
    public static int initCount = 0;
    public static final int INLINE_CONST = 42;
    public static final String INLINE_STR = "inlined";
    public static final int RUNTIME_FINAL = compute();

    static {
        initCount++;
    }

    private static int compute() {
        return 99;
    }
}
