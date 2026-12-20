package pa;

public class SamePkgCaller {
    public static int step(Base b, int x) {
        int c = b.counter;
        b.counter = (c + 1) & 0xFF;
        int s = b.seq;
        b.seq = s + 1;
        return c + s + b.factor + b.tag.length()
            + b.compute(x) + b.leaf(x) + b.transform(x) + b.sealedOp(x) + b.widened(x)
            + Base.staticOp(x) + Base.CONST_MASK;
    }
}
