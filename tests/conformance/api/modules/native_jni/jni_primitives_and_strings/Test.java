public class Test {
    static {
        System.loadLibrary("jni_basic");
    }

    private static native int addInts(int a, int b);
    private static native int sumIntArray(int[] arr);
    private static native String echoString(String s);

    public static void main(String[] args) {
        System.out.println("ADD:" + addInts(17, 25));
        System.out.println("SUM:" + sumIntArray(new int[] { 2, 4, 6, 8 }));
        System.out.println("ECHO:" + echoString("jni-hello"));
    }
}
