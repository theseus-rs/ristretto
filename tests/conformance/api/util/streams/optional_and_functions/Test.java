import java.util.*;
import java.util.function.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Optional<String> present = Optional.of("hello");
        Optional<String> empty = Optional.ofNullable(null);
        Checks.assertTrue(present.isPresent() && !empty.isPresent(), "isPresent");
        Checks.assertEquals(present.map(String::toUpperCase).get(), "HELLO", "Optional.map");
        Checks.assertEquals(present.filter(s -> s.length() > 10).orElse("fallback"), "fallback", "Optional.filter");
        Checks.assertEquals(empty.orElseGet(() -> "lazy"), "lazy", "orElseGet");
        Checks.assertThrows(NoSuchElementException.class, empty::get, "empty.get throws NSEE");
        Checks.assertThrows(NullPointerException.class, () -> Optional.of(null), "Optional.of(null) throws NPE");

        Checks.assertEquals(OptionalInt.of(7).getAsInt(), 7, "OptionalInt");
        Checks.assertEquals(OptionalLong.empty().orElse(99L), 99L, "OptionalLong");
        Checks.assertEquals(Double.doubleToRawLongBits(OptionalDouble.of(2.5).getAsDouble()), Double.doubleToRawLongBits(2.5), "OptionalDouble");

        Function<Integer, Integer> add1 = x -> x + 1;
        Function<Integer, Integer> mul2 = x -> x * 2;
        Checks.assertEquals(add1.andThen(mul2).apply(5).intValue(), 12, "andThen");
        Checks.assertEquals(add1.compose(mul2).apply(5).intValue(), 11, "compose");

        Predicate<Integer> even = x -> (x & 1) == 0;
        Predicate<Integer> gt4 = x -> x > 4;
        Checks.assertTrue(even.and(gt4).test(6), "Predicate.and");
        Checks.assertFalse(even.and(gt4).test(4), "Predicate.and false");
        Checks.assertTrue(even.negate().test(3), "Predicate.negate");

        System.out.println("API.STREAM.OPTIONAL_AND_FUNCTIONS passed");
    }
}
