package pc;

import pb.Sub;

public class ExtraSub extends Sub {
    @Override
    protected int transform(int x) {
        return (x ^ 0x1F) + this.counter;
    }
}
