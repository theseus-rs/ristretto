package pc;

import pb.Sub;

public class LateSub extends Sub {
    @Override
    protected int leaf(int x) {
        return (x ^ CONST_MASK) + 1000;
    }

    @Override
    protected int transform(int x) {
        return (x * 5) + this.factor;
    }
}
