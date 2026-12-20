package pb;

import pa.Base;
import pc.GrandSub;

public class Sub extends Base {
    public int hotSelfStep(int x) {
        int c = this.counter;
        this.counter = (c + 3) & 0xFF;
        int s = this.seq;
        this.seq = s + 1;
        this.tag = (x & 1) == 0 ? "even" : "odd";
        return c + s + this.factor + this.tag.length()
            + this.compute(x) + this.leaf(x) + this.transform(x)
            + super.transform(x) + this.sealedOp(x);
    }

    public int hotParamStep(Sub target, int x) {
        int c = target.counter;
        target.counter = (c + 1) & 0xFF;
        return c + target.factor + target.compute(x) + target.leaf(x)
            + target.transform(x) + target.sealedOp(x);
    }

    public int hotGrandParamStep(GrandSub grand, int x) {
        int c = grand.counter;
        grand.counter = (c + 2) & 0xFF;
        return c + grand.factor + grand.compute(x) + grand.leaf(x)
            + ((Sub) grand).transform(x);
    }

    public static int hotStaticStep(int x) {
        int prev = Sub.shared;
        Base.shared = (prev + 1) & 0x7F;
        return prev + Base.CONST_MASK + Sub.CONST_MASK
            + Base.staticOp(x) + Sub.staticOp(x);
    }

    @Override
    protected int transform(int x) {
        return super.transform(x) + 10;
    }

    @Override
    public int widened(int x) {
        return x + 50;
    }
}
