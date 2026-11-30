import java.lang.invoke.*;
public class Test {
    static int add(int a, int b) { return a + b; }
    public static void main(String[] args) throws Throwable {
        MethodHandle mh = MethodHandles.lookup().findStatic(Test.class, "add",
            MethodType.methodType(int.class, int.class, int.class));
        if ((int) mh.invokeExact(3, 4) != 7) throw new AssertionError("invokeExact");
        try {
            long bad = (long) mh.invokeExact(3, 4);
            throw new AssertionError("wrong type accepted: " + bad);
        } catch (WrongMethodTypeException expected) {}
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.RUNTIME-200-B passed");
    }
}
