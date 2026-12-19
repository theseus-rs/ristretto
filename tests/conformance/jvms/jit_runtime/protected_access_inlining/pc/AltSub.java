package pc;

import pb.Sub;

public class AltSub extends Sub {
    @Override
    protected int transform(int x) {
        return (x * 3) + this.counter;
    }
}
