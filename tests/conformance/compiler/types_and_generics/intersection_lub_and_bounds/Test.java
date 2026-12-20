import java.io.Serializable;

public class Test {
    static <T extends Number & Comparable<T>> T maxOf(T a, T b) {
        return a.compareTo(b) >= 0 ? a : b;
    }

    static String describeLub(boolean pick) {
        // LUB of Integer and Double is Number & Comparable<?>
        Number n = pick ? Integer.valueOf(12) : Double.valueOf(3.5);
        // LUB of String[] and Integer[] includes Cloneable & Serializable
        Serializable s = pick ? new String[] { "a" } : new Integer[] { 1 };
        return n + ":" + s.getClass().isArray();
    }

    public static void main(String[] args) {
        System.out.println("maxInt=" + maxOf(Integer.valueOf(3), Integer.valueOf(8)));
        System.out.println("maxLong=" + maxOf(Long.valueOf(99L), Long.valueOf(42L)));
        System.out.println("lubT=" + describeLub(true));
        System.out.println("lubF=" + describeLub(false));
    }
}
