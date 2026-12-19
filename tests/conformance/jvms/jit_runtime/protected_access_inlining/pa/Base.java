package pa;

public class Base {
    protected int counter = 1;
    protected final int factor = 7;
    protected volatile int seq = 0;
    protected String tag = "base";
    protected static int shared = 10;
    protected static final int CONST_MASK = 0x3F;

    protected int compute(int x) {
        return (x * factor) + counter;
    }

    protected int leaf(int x) {
        return x ^ CONST_MASK;
    }

    protected int transform(int x) {
        return x + 1;
    }

    protected final int sealedOp(int x) {
        return (x + counter) ^ factor;
    }

    protected int widened(int x) {
        return x + 5;
    }

    protected static int staticOp(int x) {
        return (x + shared) & CONST_MASK;
    }
}
