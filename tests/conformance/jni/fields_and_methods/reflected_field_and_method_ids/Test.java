import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;

public class Test {
    static {
        System.loadLibrary("jni_reflect_ids");
    }

    public static class Bean {
        public int value;
        public static int counter = 10;

        public Bean(int value) {
            this.value = value;
        }

        public int addToValue(int delta) {
            return this.value + delta;
        }

        public static int scaleCounter(int factor) {
            return counter * factor;
        }
    }

    private static native int roundTripField(Bean target, Field f, boolean isStatic, int newVal);
    private static native int roundTripMethod(Bean target, Method m, boolean isStatic, int arg);
    private static native Bean roundTripConstructor(Class<Bean> cls, Constructor<Bean> ctor, int initVal);

    public static void main(String[] args) throws Exception {
        Bean b = new Bean(55);
        Field instF = Bean.class.getDeclaredField("value");
        Field statF = Bean.class.getDeclaredField("counter");
        int oldInst = roundTripField(b, instF, false, 77);
        int oldStat = roundTripField(b, statF, true, 25);
        System.out.println("FIELDS:" + oldInst + "->" + b.value + "," + oldStat + "->" + Bean.counter);

        Method instM = Bean.class.getDeclaredMethod("addToValue", int.class);
        Method statM = Bean.class.getDeclaredMethod("scaleCounter", int.class);
        int m1 = roundTripMethod(b, instM, false, 23);
        int m2 = roundTripMethod(b, statM, true, 4);
        System.out.println("METHODS:" + m1 + "," + m2);

        Constructor<Bean> ctor = Bean.class.getDeclaredConstructor(int.class);
        Bean created = roundTripConstructor(Bean.class, ctor, 314);
        System.out.println("CTOR:" + created.value);
    }
}
