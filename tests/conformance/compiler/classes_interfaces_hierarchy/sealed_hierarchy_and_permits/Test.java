import java.util.*;

public class Test {
    sealed interface Expr {
        int eval();
    }

    static final class Num implements Expr {
        final int value;
        Num(int value) { this.value = value; }
        @Override public int eval() { return value; }
    }

    static non-sealed class Neg implements Expr {
        final Expr inner;
        Neg(Expr inner) { this.inner = inner; }
        @Override public int eval() { return -inner.eval(); }
    }

    static class DoubleNeg extends Neg {
        DoubleNeg(Expr inner) { super(inner); }
        @Override public int eval() { return inner.eval(); }
    }

    public static void main(String[] args) {
        List<String> permitted = new ArrayList<>();
        for (Class<?> c : Expr.class.getPermittedSubclasses()) {
            permitted.add(c.getSimpleName());
        }
        Collections.sort(permitted);
        System.out.println("sealed=" + Expr.class.isSealed() + " permitted=" + permitted);
        System.out.println("eval=" + new Num(5).eval() + ":" + new Neg(new Num(5)).eval() + ":" + new DoubleNeg(new Num(5)).eval());
    }
}
