import java.lang.invoke.*;
public class Test {
    public static int sub(int a, int b) { return a - b; }
    public static int inc(int x) { return x + 1; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle sub = l.findStatic(Test.class, "sub", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle inc = l.findStatic(Test.class, "inc", MethodType.methodType(int.class, int.class));
        MethodHandle bound = MethodHandles.insertArguments(sub, 0, 10);
        if ((int) bound.invokeExact(3) != 7) throw new AssertionError("insert");
        MethodHandle dropped = MethodHandles.dropArguments(bound, 0, String.class);
        if ((int) dropped.invokeExact("ignored", 4) != 6) throw new AssertionError("drop");
        MethodHandle swapped = MethodHandles.permuteArguments(sub, sub.type(), 1, 0);
        if ((int) swapped.invokeExact(3, 10) != 7) throw new AssertionError("permute");
        MethodHandle filtered = MethodHandles.filterArguments(sub, 0, inc);
        if ((int) filtered.invokeExact(9, 4) != 6) throw new AssertionError("filterArgs");
        MethodHandle fRet = MethodHandles.filterReturnValue(sub, inc);
        if ((int) fRet.invokeExact(10, 4) != 7) throw new AssertionError("filterRet");
        MethodHandle folded = MethodHandles.foldArguments(sub, inc); // sub(inc(x), x) = 1
        if ((int) folded.invokeExact(5) != 1) throw new AssertionError("fold");
        MethodHandle fill = l.findStatic(java.util.Arrays.class, "fill",
                MethodType.methodType(void.class, long[].class, int.class, int.class, long.class));
        MethodHandle range = MethodHandles.insertArguments(fill, 1, 1, 3, 141L);
        long[] data = {9, 9, 9, 9};
        range.invokeExact(data);
        if (!java.util.Arrays.equals(data, new long[] {9, 141, 141, 9})) throw new AssertionError("bound range");
        MethodHandle nullArray = MethodHandles.insertArguments(range, 0, (Object) null);
        try {
            nullArray.invokeExact();
            throw new AssertionError("expected null array");
        } catch (NullPointerException expected) {
            // The null capture reaches the target unchanged.
        }
        System.out.println("API.INVOKE.COMBINATORS_ADAPT passed");
    }
}
