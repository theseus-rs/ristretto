import java.util.function.*;
public class Test {
    int base = 100;
    IntUnaryOperator makeAdder(int delta) { return x -> this.base + delta + x; }
    public static void main(String[] args) {
        IntBinaryOperator stateless = (a, b) -> a * b;
        IntUnaryOperator adder = new Test().makeAdder(20);
        if (stateless.applyAsInt(6, 7) != 42 || adder.applyAsInt(3) != 123) throw new AssertionError("lambda");
        System.out.println("JLS.15.27.LAMBDA_CAPTURE passed");
    }
}
