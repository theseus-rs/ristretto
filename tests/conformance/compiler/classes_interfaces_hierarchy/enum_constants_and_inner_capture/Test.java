public class Test {
    enum Op {
        ADD {
            @Override int apply(int a, int b) { return a + b; }
        },
        MUL {
            @Override int apply(int a, int b) { return a * b; }
        };
        abstract int apply(int a, int b);
    }

    final int factor;
    Test(int factor) { this.factor = factor; }

    class Inner {
        int compute(int delta) {
            final int captured = delta + 1;
            Runnable r = new Runnable() {
                @Override public void run() {}
            };
            r.run();
            return Test.this.factor * captured;
        }
    }

    public static void main(String[] args) {
        Test outer = new Test(4);
        Test.Inner inner = outer.new Inner();
        System.out.println("add=" + Op.ADD.apply(3, 5) + " mul=" + Op.MUL.apply(3, 5));
        System.out.println("inner=" + inner.compute(6));
    }
}
