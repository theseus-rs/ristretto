import java.lang.invoke.*;
import java.lang.reflect.Method;
public class Test {
    private static int secret() { return 99; }
    public static int pub() { return 1; }
    public static void main(String[] args) throws Throwable {
        Method m = Test.class.getDeclaredMethod("secret");
        MethodHandle mh = MethodHandles.lookup().unreflect(m);
        if ((int) mh.invokeExact() != 99) throw new AssertionError("unreflect");
        MethodHandleInfo info = MethodHandles.lookup().revealDirect(mh);
        if (!"secret".equals(info.getName()) || info.getReferenceKind() != MethodHandleInfo.REF_invokeStatic) {
            throw new AssertionError("revealDirect");
        }
        try {
            MethodHandles.publicLookup().findStatic(Test.class, "secret", MethodType.methodType(int.class));
            throw new AssertionError("publicLookup accessed private");
        } catch (IllegalAccessException expected) {}
        System.out.println("API.INVOKE.UNREFLECT_ACCESS passed");
    }
}
