import java.util.List;
public class Test {
    public static void main(String[] args) {
        var anon = new Object() { int extra = 42; };
        var list = List.of(1, 2, 3);
        int sum = 0;
        for (var n : list) sum += n;
        if (anon.extra != 42 || sum != 6) throw new AssertionError("var inference");
        System.out.println("JLS.14.4.LOCAL_VAR_INFERENCE passed");
    }
}
