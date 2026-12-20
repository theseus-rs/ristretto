public class Test {
    static {
        System.loadLibrary("jni_field_edges");
    }

    public interface Constants {
        int IFACE_CONST = 9001;
    }

    public static class Box implements Constants {
        public volatile boolean vBool = false;
        public volatile byte vByte = 0;
        public volatile char vChar = 0;
        public volatile short vShort = 0;
        public volatile long vLong = 0L;
    }

    private static native String checkSubwordAndVolatile(Box box);
    private static native boolean missingMethodAndClear(Class<?> cls);

    public static void main(String[] args) {
        Box b = new Box();
        System.out.println("NATIVE:" + checkSubwordAndVolatile(b));
        System.out.println("JAVA:" + b.vBool + "," + b.vByte + "," + ((int) b.vChar) + "," + b.vShort + "," + b.vLong);
        System.out.println("MISSING_CLEARED:" + missingMethodAndClear(Box.class));
    }
}
