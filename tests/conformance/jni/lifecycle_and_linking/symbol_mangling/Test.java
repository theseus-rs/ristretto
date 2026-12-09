public class Test {
    static {
        System.loadLibrary("jni_mangle");
    }

    public static class Inner_Class {
        public static native int inner_method(int x);
    }

    private static native int simple(int a);
    private static native int with_underscore(int a);
    private static native int overloaded(int a);
    private static native int overloaded(String s, int[] arr, String[][] matrix);
    private static native int caf\u00e9(int a);
    private static native int missingSymbol();

    public static void main(String[] args) {
        System.out.println("SIMPLE:" + simple(7));
        System.out.println("UNDERSCORE:" + with_underscore(11));
        System.out.println("INNER:" + Inner_Class.inner_method(13));
        System.out.println("OVERLOAD_I:" + overloaded(20));
        System.out.println(
            "OVERLOAD_OBJ:" + overloaded("hi", new int[] { 1, 2, 3 }, new String[][] { { "a" }, { "b", "c" } })
        );
        System.out.println("UNICODE:" + caf\u00e9(5));
        try {
            missingSymbol();
            System.out.println("MISSING:UNEXPECTED_OK");
        } catch (UnsatisfiedLinkError e) {
            System.out.println("MISSING:UNSATISFIED_LINK");
        }
    }
}
