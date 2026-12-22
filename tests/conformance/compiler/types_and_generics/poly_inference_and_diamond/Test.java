import java.util.*;
import java.util.function.Function;

public class Test {
    static abstract class Box<T> {
        final T value;
        Box(T value) { this.value = value; }
        abstract String tag();
    }

    static <T, R> List<R> mapAll(List<T> in, Function<T, R> fn) {
        List<R> out = new ArrayList<>();
        for (T item : in) {
            out.add(fn.apply(item));
        }
        return out;
    }

    public static void main(String[] args) {
        List<Integer> lens = mapAll(List.of("hi", "world"), String::length);
        // Java 9+ anonymous diamond inference
        Box<String> anon = new Box<>("payload") {
            @Override
            String tag() {
                return "anon:" + value.toUpperCase(Locale.ROOT);
            }
        };
        // Target-typed conditional poly expression
        List<String> chosen = args.length == 0 ? Collections.emptyList() : List.of("x");
        System.out.println("lens=" + lens);
        System.out.println("anon=" + anon.tag());
        System.out.println("chosen=" + chosen.size());
    }
}
