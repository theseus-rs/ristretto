import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    static int add(int a, int b) { return a + b; }
    static int combine3(int folded, int a, int b) { return folded * 10 + a + b; }
    static int square(int x) { return x * x; }
    static int neg(int x) { return -x; }
    static int mayThrow(int x) {
        if (x < 0) {
            throw new IllegalArgumentException("neg:" + x);
        }
        return x * 3;
    }
    static int recover(IllegalArgumentException e, int x) {
        return -x + 100;
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle mhAdd = l.findStatic(Test.class, "add", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle mhCombine3 = l.findStatic(Test.class, "combine3", MethodType.methodType(int.class, int.class, int.class, int.class));
        MethodHandle mhSquare = l.findStatic(Test.class, "square", MethodType.methodType(int.class, int.class));
        MethodHandle mhNeg = l.findStatic(Test.class, "neg", MethodType.methodType(int.class, int.class));

        MethodHandle folded = MethodHandles.foldArguments(mhCombine3, mhAdd);
        System.out.println("FOLD:" + (int) folded.invokeExact(3, 4)); // (3+4)*10 + 3 + 4 = 77

        MethodHandle filteredArgs = MethodHandles.filterArguments(mhAdd, 0, mhSquare, mhNeg);
        System.out.println("FILTER_ARGS:" + (int) filteredArgs.invokeExact(5, 3)); // 25 + (-3) = 22

        MethodHandle filteredRet = MethodHandles.filterReturnValue(mhAdd, mhSquare);
        System.out.println("FILTER_RET:" + (int) filteredRet.invokeExact(2, 4)); // 36

        MethodHandle permuted = MethodHandles.permuteArguments(mhCombine3,
                MethodType.methodType(int.class, int.class, int.class), 1, 0, 1);
        System.out.println("PERMUTE:" + (int) permuted.invokeExact(2, 5)); // 5*10 + 2 + 5 = 57

        MethodHandle mhThrow = l.findStatic(Test.class, "mayThrow", MethodType.methodType(int.class, int.class));
        MethodHandle mhRec = l.findStatic(Test.class, "recover", MethodType.methodType(int.class, IllegalArgumentException.class, int.class));
        MethodHandle caught = MethodHandles.catchException(mhThrow, IllegalArgumentException.class, mhRec);
        System.out.println("CATCH_OK:" + (int) caught.invokeExact(7) + "|CATCH_ERR:" + (int) caught.invokeExact(-4));
    }
}
