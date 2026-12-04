import java.util.*;
import support.Checks;

public class Test {
    static <T> List<T> emptyTyped() {
        return new ArrayList<T>();
    }

    @SafeVarargs
    static <T> List<T> listOf(T... items) {
        return Arrays.asList(items);
    }

    static class Box<T> {
        T val;
        Box(T v) { this.val = v; }
        T get() { return val; }
        void set(T v) { this.val = v; }
    }

    static class StringBox extends Box<String> {
        StringBox(String s) { super(s); }
        @Override String get() { return "[" + super.get() + "]"; }
        @Override void set(String s) { super.set(s.toUpperCase()); }
    }

    public static void main(String[] args) {
        List<String> empty = Test.<String>emptyTyped();
        Checks.assertEquals(empty.size(), 0, "explicit type witness");

        List<Integer> nums = listOf(1, 2, 3);
        Checks.assertEquals(nums.toString(), "[1, 2, 3]", "generic varargs");

        Box<String> poly = new StringBox("hi");
        poly.set("abc");
        Checks.assertEquals(poly.get(), "[ABC]", "bridge method dispatch");

        // Bridge method enforces runtime cast via raw Box
        @SuppressWarnings("rawtypes")
        Box raw = poly;
        Checks.assertThrows(ClassCastException.class, () -> raw.set(Integer.valueOf(42)), "bridge CCE");

        System.out.println("JLS.15.12.GENERIC_METHOD_INFERENCE_RUNTIME passed");
    }
}
