import java.lang.invoke.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        MethodHandle get = MethodHandles.arrayElementGetter(String[].class);
        MethodHandle set = MethodHandles.arrayElementSetter(String[].class);
        String[] arr = new String[2];
        set.invokeExact(arr, 1, "hello");
        if (!"hello".equals((String) get.invokeExact(arr, 1))) throw new AssertionError("array handle");
        try { String s = (String) get.invokeExact(arr, 5); throw new AssertionError("expected AIOOBE, got " + s); }
        catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("API.INVOKE.ARRAY_HANDLES passed");
    }
}
