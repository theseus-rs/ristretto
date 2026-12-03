import java.lang.invoke.*;
import java.util.function.IntUnaryOperator;
import support.Checks;

public class Test {
    static int square(int x) { return x * x; }
    static int body(int acc, int i) { return acc + i; }
    static int cleanup(Throwable t, int result, int[] flag) {
        flag[0] = 1;
        return result + 10;
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();

        // LambdaMetafactory
        MethodHandle impl = lookup.findStatic(Test.class, "square", MethodType.methodType(int.class, int.class));
        CallSite lcs = LambdaMetafactory.metafactory(
            lookup,
            "applyAsInt",
            MethodType.methodType(IntUnaryOperator.class),
            MethodType.methodType(int.class, int.class),
            impl,
            MethodType.methodType(int.class, int.class)
        );
        IntUnaryOperator fn = (IntUnaryOperator) lcs.getTarget().invokeExact();
        Checks.assertEquals(fn.applyAsInt(9), 81, "LambdaMetafactory square(9)");

        // StringConcatFactory
        CallSite scs = StringConcatFactory.makeConcatWithConstants(
            lookup,
            "concat",
            MethodType.methodType(String.class, String.class, int.class),
            "[\u0001=\u0001]"
        );
        String s = (String) scs.getTarget().invokeExact("ans", 42);
        Checks.assertEquals(s, "[ans=42]", "StringConcatFactory");

        // MethodHandles.countedLoop: sum i = 0..n-1
        MethodHandle init = MethodHandles.constant(int.class, 0);
        MethodHandle step = lookup.findStatic(Test.class, "body", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle loop = MethodHandles.countedLoop(MethodHandles.identity(int.class), init, step);
        Checks.assertEquals((int) loop.invokeExact(10), 45, "countedLoop sum 0..9");

        // MethodHandles.tryFinally
        MethodHandle target = MethodHandles.dropArguments(MethodHandles.constant(int.class, 5), 0, int[].class);
        MethodHandle fin = lookup.findStatic(Test.class, "cleanup", MethodType.methodType(int.class, Throwable.class, int.class, int[].class));
        MethodHandle tf = MethodHandles.tryFinally(target, fin);
        int[] flag = new int[]{0};
        Checks.assertEquals((int) tf.invokeExact(flag), 15, "tryFinally result");
        Checks.assertEquals(flag[0], 1, "tryFinally ran cleanup");

        System.out.println("API.INVOKE.LAMBDA_AND_CONCAT_FACTORIES passed");
    }
}
