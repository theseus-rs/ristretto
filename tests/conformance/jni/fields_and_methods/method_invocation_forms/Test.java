public class Test {
    static {
        System.loadLibrary("jni_methods");
    }

    public static class Base {
        public int voidCounter = 0;

        public String mObj(int x) { return "base:" + x; }
        public boolean mZ(boolean v) { return !v; }
        public byte mB(byte v) { return (byte) (v + 1); }
        public char mC(char v) { return (char) (v + 1); }
        public short mS(short v) { return (short) (v + 2); }
        public int mI(int v) { return v + 10; }
        public long mJ(long v) { return v + 100L; }
        public float mF(float v) { return v + 1.5f; }
        public double mD(double v) { return v + 2.5; }
        public void mV(int delta) { voidCounter += delta; }
    }

    public static class Sub extends Base {
        @Override public String mObj(int x) { return "sub:" + x; }
        @Override public boolean mZ(boolean v) { return v; }
        @Override public byte mB(byte v) { return (byte) (v + 10); }
        @Override public char mC(char v) { return (char) (v + 2); }
        @Override public short mS(short v) { return (short) (v + 20); }
        @Override public int mI(int v) { return v + 100; }
        @Override public long mJ(long v) { return v + 1000L; }
        @Override public float mF(float v) { return v + 10.5f; }
        @Override public double mD(double v) { return v + 20.5; }
        @Override public void mV(int delta) { voidCounter += delta * 10; }

        public static int staticVoidCounter = 0;
        public static String sObj(int x) { return "stat:" + x; }
        public static boolean sZ(boolean v) { return !v; }
        public static byte sB(byte v) { return (byte) (v - 3); }
        public static char sC(char v) { return (char) (v + 3); }
        public static short sS(short v) { return (short) (v - 4); }
        public static int sI(int v) { return v * 3; }
        public static long sJ(long v) { return v * 5L; }
        public static float sF(float v) { return v * 2.0f; }
        public static double sD(double v) { return v * 4.0; }
        public static void sV(int delta) { staticVoidCounter += delta; }
    }

    private static native String testVirtualForms(Sub target);
    private static native String testNonvirtualForms(Sub target, Class<?> baseCls);
    private static native String testStaticForms(Class<?> subCls);
    private static native void lookupMissingMethod(Class<?> subCls);

    public static void main(String[] args) {
        Sub s = new Sub();
        System.out.println("VIRTUAL:" + testVirtualForms(s) + ":void=" + s.voidCounter);
        s.voidCounter = 0;
        System.out.println("NONVIRTUAL:" + testNonvirtualForms(s, Base.class) + ":void=" + s.voidCounter);
        System.out.println("STATIC:" + testStaticForms(Sub.class) + ":void=" + Sub.staticVoidCounter);
        try {
            lookupMissingMethod(Sub.class);
            System.out.println("MISSING:UNEXPECTED_OK");
        } catch (NoSuchMethodError e) {
            System.out.println("MISSING:NSME");
        }
    }
}
