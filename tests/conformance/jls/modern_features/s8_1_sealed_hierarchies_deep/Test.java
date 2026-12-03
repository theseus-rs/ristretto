import java.util.*;
import support.Checks;

public class Test {
    sealed interface Expr permits Lit, Add, Extensible {}
    record Lit(int v) implements Expr {}
    record Add(Expr l, Expr r) implements Expr {}
    non-sealed static class Extensible implements Expr {
        int eval() { return 0; }
    }
    static class CustomExt extends Extensible {
        @Override int eval() { return 100; }
    }

    static int eval(Expr e) {
        if (e instanceof Lit) return ((Lit) e).v();
        if (e instanceof Add) return eval(((Add) e).l()) + eval(((Add) e).r());
        return ((Extensible) e).eval();
    }

    public static void main(String[] args) {
        Checks.assertTrue(Expr.class.isSealed(), "Expr isSealed");
        Checks.assertFalse(Lit.class.isSealed(), "Lit not sealed");
        Checks.assertFalse(Extensible.class.isSealed(), "non-sealed not sealed");
        Checks.assertFalse(CustomExt.class.isSealed(), "CustomExt not sealed");

        Class<?>[] permitted = Expr.class.getPermittedSubclasses();
        Checks.assertEquals(permitted.length, 3, "3 permitted subclasses");
        Set<Class<?>> set = new HashSet<Class<?>>(Arrays.asList(permitted));
        Checks.assertTrue(set.contains(Lit.class) && set.contains(Add.class) && set.contains(Extensible.class), "permitted set");
        Checks.assertTrue(CustomExt.class.getPermittedSubclasses() == null, "unsealed returns null");

        Expr tree = new Add(new Lit(20), new Add(new Lit(22), new CustomExt()));
        Checks.assertEquals(eval(tree), 142, "eval sealed hierarchy");

        System.out.println("JLS.8.1.SEALED_HIERARCHIES_DEEP passed");
    }
}
