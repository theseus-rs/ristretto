public class Test {
    static {
        System.loadLibrary("jni_fields");
    }

    public static class Parent {
        public int shadowed = 100;
        public long inheritedLong = 1234567890123L;
    }

    public static class Holder extends Parent {
        public int shadowed = 200;

        public boolean fZ = true;
        public byte fB = -42;
        public char fC = 'Q';
        public short fS = -1234;
        public int fI = 987654;
        public long fJ = -9876543210987L;
        public float fF = 3.25f;
        public double fD = -12.75;
        public String fL = "init";

        public static boolean sZ = false;
        public static byte sB = 19;
        public static char sC = 'Z';
        public static short sS = 4321;
        public static int sI = -555;
        public static long sJ = 777777777777L;
        public static float sF = -6.5f;
        public static double sD = 99.125;
        public static String sL = "static-init";
    }

    private static native String exerciseInstanceFields(Holder h);
    private static native String exerciseStaticFields(Class<?> holderCls);
    private static native String exerciseShadowedAndInherited(Holder h, Class<?> parentCls, Class<?> holderCls);
    private static native void lookupMissingField(Class<?> holderCls);

    public static void main(String[] args) {
        Holder h = new Holder();
        System.out.println("INST_READ:" + exerciseInstanceFields(h));
        System.out.println(
            "INST_AFTER:" + h.fZ + "," + h.fB + "," + h.fC + "," + h.fS + "," + h.fI
                + "," + h.fJ + "," + h.fF + "," + h.fD + "," + h.fL
        );

        System.out.println("STAT_READ:" + exerciseStaticFields(Holder.class));
        System.out.println(
            "STAT_AFTER:" + Holder.sZ + "," + Holder.sB + "," + Holder.sC + "," + Holder.sS
                + "," + Holder.sI + "," + Holder.sJ + "," + Holder.sF + "," + Holder.sD + "," + Holder.sL
        );

        System.out.println("SHADOW:" + exerciseShadowedAndInherited(h, Parent.class, Holder.class));
        System.out.println("SHADOW_AFTER:" + ((Parent) h).shadowed + "," + h.shadowed + "," + h.inheritedLong);

        try {
            lookupMissingField(Holder.class);
            System.out.println("MISSING:UNEXPECTED_OK");
        } catch (NoSuchFieldError e) {
            System.out.println("MISSING:NSFE");
        }
    }
}
