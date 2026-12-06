import java.lang.invoke.CallSite;
import java.lang.invoke.LambdaMetafactory;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.util.function.IntUnaryOperator;

public class Test {
    public static int triple(int v) {
        return v * 3;
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandle target = lookup.findStatic(Test.class, "triple", MethodType.methodType(int.class, int.class));
        CallSite site = LambdaMetafactory.metafactory(
                lookup,
                "applyAsInt",
                MethodType.methodType(IntUnaryOperator.class),
                MethodType.methodType(int.class, int.class),
                target,
                MethodType.methodType(int.class, int.class));
        IntUnaryOperator fn = (IntUnaryOperator) site.getTarget().invokeExact();
        System.out.println("LMF:" + fn.applyAsInt(14));
    }
}
