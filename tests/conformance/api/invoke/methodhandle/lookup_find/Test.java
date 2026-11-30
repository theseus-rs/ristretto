import java.lang.invoke.*;
public class Test {
    public static int sf = 3;
    public int f = 5;
    public Test(int f) { this.f = f; }
    public static int add(int a, int b) { return a + b; }
    public int mul(int k) { return f * k; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle hStatic = l.findStatic(Test.class, "add", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle hCtor = l.findConstructor(Test.class, MethodType.methodType(void.class, int.class));
        MethodHandle hVirt = l.findVirtual(Test.class, "mul", MethodType.methodType(int.class, int.class));
        MethodHandle hGet = l.findGetter(Test.class, "f", int.class);
        MethodHandle hSet = l.findSetter(Test.class, "f", int.class);
        MethodHandle hSGet = l.findStaticGetter(Test.class, "sf", int.class);
        MethodHandle hSSet = l.findStaticSetter(Test.class, "sf", int.class);
        Test obj = (Test) hCtor.invokeExact(7);
        hSet.invokeExact(obj, 9);
        hSSet.invokeExact(11);
        if ((int) hStatic.invokeExact(2, 3) != 5 || (int) hGet.invokeExact(obj) != 9
                || (int) hVirt.invokeExact(obj, 4) != 36 || (int) hSGet.invokeExact() != 11) {
            throw new AssertionError("lookup find");
        }
        System.out.println("API.INVOKE.LOOKUP_FIND passed");
    }
}
