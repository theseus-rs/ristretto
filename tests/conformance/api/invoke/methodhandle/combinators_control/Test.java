import java.lang.invoke.*;
public class Test {
    public static boolean isPos(int x) { return x > 0; }
    public static int boom(int x) { throw new IllegalArgumentException("neg:" + x); }
    public static int recover(IllegalArgumentException e, int x) { return -x; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle test = l.findStatic(Test.class, "isPos", MethodType.methodType(boolean.class, int.class));
        MethodHandle pos = MethodHandles.identity(int.class);
        MethodHandle neg = MethodHandles.dropArguments(MethodHandles.constant(int.class, 0), 0, int.class);
        MethodHandle g = MethodHandles.guardWithTest(test, pos, neg);
        if ((int) g.invokeExact(5) != 5 || (int) g.invokeExact(-3) != 0) throw new AssertionError("guard");
        MethodHandle boom = l.findStatic(Test.class, "boom", MethodType.methodType(int.class, int.class));
        MethodHandle rec = l.findStatic(Test.class, "recover", MethodType.methodType(int.class, IllegalArgumentException.class, int.class));
        MethodHandle caught = MethodHandles.catchException(boom, IllegalArgumentException.class, rec);
        if ((int) caught.invokeExact(-7) != 7) throw new AssertionError("catchException");
        System.out.println("API.INVOKE.COMBINATORS_CONTROL passed");
    }
}
