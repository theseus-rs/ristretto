public class Test {
    static {
        System.loadLibrary("jni_refs");
    }

    private static native String testRefTypesAndSame(Object a, Object b);
    private static native String testLocalFramesAndCapacity();
    private static native void storeGlobalAndWeak(String s);
    private static native String readGlobalAndWeak();
    private static native void clearGlobalAndWeak();

    public static void main(String[] args) {
        Object o1 = new Object();
        Object o2 = new Object();
        System.out.println("REF_TYPES:" + testRefTypesAndSame(o1, o2));
        System.out.println("FRAMES:" + testLocalFramesAndCapacity());

        String held = new String("persistent-global");
        storeGlobalAndWeak(held);
        System.out.println("HELD:" + readGlobalAndWeak());
        clearGlobalAndWeak();
        System.out.println("CLEARED:" + readGlobalAndWeak());
    }
}
