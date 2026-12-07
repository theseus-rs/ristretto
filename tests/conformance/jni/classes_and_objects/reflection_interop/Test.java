import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;

public class Test {
    static {
        System.loadLibrary("jni_reflect");
    }

    public static class Sample {
        public static int staticNum = 50;
        public int instNum;

        public Sample(int v) {
            this.instNum = v;
        }

        public int addInst(int delta) {
            return this.instNum + delta;
        }

        public static int mulStatic(int a, int b) {
            return a * b;
        }
    }

    private static native int invokeFromReflectedMethod(Method m, Sample target, int delta);
    private static native Sample constructFromReflectedCtor(Constructor<?> ctor, Class<?> cls, int init);
    private static native int readAndBumpFromReflectedField(Field f, Sample target, int add);
    private static native int readStaticFromReflectedField(Field f, Class<?> cls);
    private static native Object toReflectedMethod(Class<?> cls, String name, String sig, boolean isStatic);
    private static native Field toReflectedField(Class<?> cls, String name, String sig, boolean isStatic);

    public static void main(String[] args) throws Exception {
        Sample s = new Sample(15);
        Method addInst = Sample.class.getDeclaredMethod("addInst", int.class);
        System.out.println("FROM_METHOD:" + invokeFromReflectedMethod(addInst, s, 7));

        Constructor<Sample> ctor = Sample.class.getDeclaredConstructor(int.class);
        Sample s2 = constructFromReflectedCtor(ctor, Sample.class, 88);
        System.out.println("FROM_CTOR:" + s2.instNum);

        Field instF = Sample.class.getDeclaredField("instNum");
        System.out.println("FROM_INST_FIELD:" + readAndBumpFromReflectedField(instF, s2, 12) + ":" + s2.instNum);

        Field statF = Sample.class.getDeclaredField("staticNum");
        System.out.println("FROM_STATIC_FIELD:" + readStaticFromReflectedField(statF, Sample.class));

        Method rmInst = (Method) toReflectedMethod(Sample.class, "addInst", "(I)I", false);
        System.out.println("TO_METHOD_INST:" + rmInst.invoke(s, 5));

        Method rmStat = (Method) toReflectedMethod(Sample.class, "mulStatic", "(II)I", true);
        System.out.println("TO_METHOD_STAT:" + rmStat.invoke(null, 6, 9));

        Constructor<?> rCtor = (Constructor<?>) toReflectedMethod(Sample.class, "<init>", "(I)V", false);
        Sample s3 = (Sample) rCtor.newInstance(33);
        System.out.println("TO_CTOR:" + s3.instNum);

        Field rfInst = toReflectedField(Sample.class, "instNum", "I", false);
        System.out.println("TO_FIELD_INST:" + rfInst.getInt(s3));

        Field rfStat = toReflectedField(Sample.class, "staticNum", "I", true);
        System.out.println("TO_FIELD_STAT:" + rfStat.getInt(null));
    }
}
