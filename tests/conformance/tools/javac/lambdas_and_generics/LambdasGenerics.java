import java.util.Arrays;
import java.util.List;
import java.util.stream.Collectors;

public class LambdasGenerics {
    public static <T> List<String> mapAll(List<T> items) {
        return items.stream()
            .map(Object::toString)
            .map(s -> s.toUpperCase())
            .collect(Collectors.toList());
    }

    public static void main(String[] args) {
        System.out.println(mapAll(Arrays.asList("a", "b")));
    }
}
