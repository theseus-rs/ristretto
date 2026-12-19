package pkgb;

import pkga.Base;
import pkgc.GrandSub;

public class Sub extends Base {
    public int accessSelf(int delta) {
        int prev = this.protInt;
        this.protInt = prev + delta;
        int vol = this.protVolatile;
        this.protVolatile = vol + 1;
        this.protRef = "sub";
        int m = this.protMethod(delta);
        int ov = this.protOverridden(delta);
        int sup = super.protOverridden(delta);
        return prev + vol + m + ov + sup + this.protFinalInt + this.protRef.length();
    }

    public int accessSubParam(Sub other, int delta) {
        int prev = other.protInt;
        other.protInt = prev + delta;
        int m = other.protMethod(delta);
        int ov = other.protOverridden(delta);
        return prev + m + ov + other.protFinalInt;
    }

    public int accessGrandSubParam(GrandSub grand, int delta) {
        int prev = grand.protInt;
        grand.protInt = prev + delta;
        int m = grand.protMethod(delta);
        int ov = ((Sub) grand).protOverridden(delta);
        return prev + m + ov + grand.protFinalInt;
    }

    public static int accessStaticViaBase(int delta) {
        int prev = Base.protStaticInt;
        Base.protStaticInt = prev + delta;
        int sm = Base.protStaticMethod(delta);
        return prev + sm + Base.protStaticFinalInt;
    }

    public static int accessStaticViaSub(int delta) {
        int prev = Sub.protStaticInt;
        Sub.protStaticInt = prev + delta;
        int sm = Sub.protStaticMethod(delta);
        return prev + sm + Sub.protStaticFinalInt;
    }

    @Override
    protected int protOverridden(int x) {
        return super.protOverridden(x) + 10;
    }

    @Override
    public int protWidened(int x) {
        return x + 30;
    }
}
