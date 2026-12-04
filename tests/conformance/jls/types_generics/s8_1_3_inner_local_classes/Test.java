import support.Checks;

public class Test {
    private final String label;

    Test(String label) {
        this.label = label;
    }

    class Inner {
        final String label = "inner";
        String both() {
            return Test.this.label + "/" + this.label;
        }
        class DeepInner {
            String all() {
                return Test.this.label + "/" + Inner.this.label + "/deep";
            }
        }
    }

    static String localCapture(final int base) {
        int eff = base * 2;
        class Local {
            int compute(int delta) {
                return base + eff + delta;
            }
        }
        return "local=" + new Local().compute(5);
    }

    static abstract class Base {
        final int v;
        Base(int v) { this.v = v; }
        abstract int eval();
    }

    public static void main(String[] args) {
        Test outer = new Test("outer");
        Inner inner = outer.new Inner();
        Inner.DeepInner deep = inner.new DeepInner();
        Checks.assertEquals(inner.both(), "outer/inner", "qualified Outer.this");
        Checks.assertEquals(deep.all(), "outer/inner/deep", "multi-level nested inner");
        Checks.assertEquals(localCapture(10), "local=35", "local class capture");

        int factor = 3;
        Base anon = new Base(7) {
            @Override
            int eval() { return v * factor; }
        };
        Checks.assertEquals(anon.eval(), 21, "anonymous subclass with ctor arg + capture");

        System.out.println("JLS.8.1.3.INNER_LOCAL_CLASSES passed");
    }
}
