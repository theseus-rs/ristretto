import java.lang.invoke.*;
public class Test {
    enum Color { RED, BLUE }
    public static final int ANSWER = 42;
    public static int add(int a, int b) { return a + b; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        if (ConstantBootstraps.nullConstant(l, "_", String.class) != null) throw new AssertionError("null");
        if (ConstantBootstraps.enumConstant(l, "BLUE", Color.class) != Color.BLUE) throw new AssertionError("enum");
        if ((Integer) ConstantBootstraps.getStaticFinal(l, "ANSWER", int.class, Test.class) != 42) throw new AssertionError("staticFinal");
        MethodHandle mh = l.findStatic(Test.class, "add", MethodType.methodType(int.class, int.class, int.class));
        if ((Integer) ConstantBootstraps.invoke(l, "_", int.class, mh, 19, 23) != 42) throw new AssertionError("invoke");
        System.out.println("API.INVOKE.CONSTANT_BOOTSTRAPS passed");
    }
}
