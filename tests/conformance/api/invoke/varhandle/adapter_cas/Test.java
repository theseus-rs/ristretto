import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.VarHandle;

public class Test {
    static int parses, formats;
    static int parse(int radix, String value) { parses++; return Integer.parseInt(value, radix); }
    static String format(int radix, int value) { formats++; return Integer.toString(value, radix); }

    public static void main(String[] args) throws Exception {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        VarHandle array = MethodHandles.arrayElementVarHandle(int[].class);
        filteredCas(lookup, array);
        System.out.println("VarHandle filtered CAS passed");
    }

    static void filteredCas(MethodHandles.Lookup lookup, VarHandle array) throws Exception {
        MethodHandle parse = lookup.findStatic(Test.class, "parse", MethodType.methodType(int.class, int.class, String.class));
        MethodHandle format = lookup.findStatic(Test.class, "format", MethodType.methodType(String.class, int.class, int.class));
        VarHandle hex = MethodHandles.filterValue(array, parse, format).withInvokeExactBehavior();
        int[] values = {26};
        parses = formats = 0;
        try {
            boolean ignored = hex.compareAndSet((Object) values, 0, 16, "1a", "2f");
            throw new AssertionError("adapted an exact receiver");
        } catch (java.lang.invoke.WrongMethodTypeException expected) {}
        if (parses != 0 || formats != 0 || values[0] != 26) throw new AssertionError("filters ran before type check");
        if (hex.compareAndSet(values, 0, 16, "ff", "2f") || values[0] != 26 || parses != 2 || formats != 0) {
            throw new AssertionError("mismatching filtered CAS");
        }
        MethodHandle cas = hex.toMethodHandle(VarHandle.AccessMode.COMPARE_AND_SET);
        try {
            if (!(boolean) cas.invokeExact(values, 0, 16, "1a", "2f")) throw new AssertionError("matching filtered CAS");
        } catch (Throwable failure) {
            throw new AssertionError("bound CAS", failure);
        }
        if (values[0] != 47 || parses != 4 || formats != 0) throw new AssertionError("CAS filter counts");
        parses = formats = 0;
    }
}
