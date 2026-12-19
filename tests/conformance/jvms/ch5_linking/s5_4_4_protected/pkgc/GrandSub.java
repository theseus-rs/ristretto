package pkgc;

import pkgb.Sub;

public class GrandSub extends Sub {
    public int accessFromGrandSub(GrandSub other, int delta) {
        int prev = this.protInt;
        other.protInt = other.protInt + delta;
        int m = this.protMethod(delta) + other.protMethod(delta);
        int ov = this.protOverridden(delta);
        int sup = super.protOverridden(delta);
        return prev + m + ov + sup + this.protFinalInt + protStaticFinalInt + protStaticMethod(delta);
    }

    @Override
    protected int protOverridden(int x) {
        return super.protOverridden(x) + 100;
    }
}
