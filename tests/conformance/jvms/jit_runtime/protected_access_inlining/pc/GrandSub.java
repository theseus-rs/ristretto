package pc;

import pb.Sub;

public class GrandSub extends Sub {
    public int hotGrandStep(GrandSub other, int x) {
        int c = this.counter;
        other.counter = (other.counter + 1) & 0xFF;
        return c + this.factor + this.compute(x) + other.compute(x)
            + this.leaf(x) + this.transform(x) + super.transform(x)
            + this.sealedOp(x) + protStaticHelper(x);
    }

    private static int protStaticHelper(int x) {
        return staticOp(x) + CONST_MASK;
    }

    @Override
    protected int transform(int x) {
        return super.transform(x) + 100;
    }
}
