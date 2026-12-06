import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;

public class Test {
    public static void main(String[] args) throws Throwable {
        MethodHandle intCtor = MethodHandles.arrayConstructor(int[].class);
        MethodHandle intLen = MethodHandles.arrayLength(int[].class);
        MethodHandle intGet = MethodHandles.arrayElementGetter(int[].class);
        MethodHandle intSet = MethodHandles.arrayElementSetter(int[].class);

        int[] arr = (int[]) intCtor.invokeExact(4);
        intSet.invokeExact(arr, 2, 99);
        System.out.println("INT_LEN:" + (int) intLen.invokeExact(arr) + "|VAL:" + (int) intGet.invokeExact(arr, 2));

        MethodHandle strCtor = MethodHandles.arrayConstructor(String[].class);
        MethodHandle strLen = MethodHandles.arrayLength(String[].class);
        MethodHandle strGet = MethodHandles.arrayElementGetter(String[].class);
        MethodHandle strSet = MethodHandles.arrayElementSetter(String[].class);

        String[] sarr = (String[]) strCtor.invokeExact(3);
        strSet.invokeExact(sarr, 1, "hello");
        System.out.println("STR_LEN:" + (int) strLen.invokeExact(sarr) + "|VAL:" + (String) strGet.invokeExact(sarr, 1));

        // Non-array class must fail with IllegalArgumentException.
        try {
            MethodHandles.arrayConstructor(String.class);
            System.out.println("NON_ARRAY_CTOR:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("NON_ARRAY_CTOR:IAE");
        }
        try {
            MethodHandles.arrayLength(String.class);
            System.out.println("NON_ARRAY_LEN:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("NON_ARRAY_LEN:IAE");
        }
    }
}
