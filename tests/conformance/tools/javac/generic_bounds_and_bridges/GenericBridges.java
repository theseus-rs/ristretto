import java.util.Arrays;
import java.util.Collections;
import java.util.List;

public class GenericBridges {
    static class Box<T> {
        private final T value;

        Box(T value) {
            this.value = value;
        }

        public T get() {
            return value;
        }
    }

    static class StringBox extends Box<String> {
        StringBox(String value) {
            super(value);
        }

        @Override
        public String get() {
            return super.get().trim();
        }
    }

    public static <T extends Comparable<T>> T maxOf(T a, T b) {
        return a.compareTo(b) >= 0 ? a : b;
    }

    public static <T> int sizeOf(List<T> items) {
        return items.size();
    }

    public static int run() {
        Box<String> b = new StringBox(" hi ");
        List<String> empty = Collections.emptyList();
        return b.get().length() + maxOf("a", "b").length() + sizeOf(Arrays.asList("x", "y")) + empty.size();
    }
}
