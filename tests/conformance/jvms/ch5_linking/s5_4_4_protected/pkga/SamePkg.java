package pkga;

public class SamePkg {
    public static int accessInstance(Base target, int delta) {
        int prev = target.protInt;
        target.protInt = prev + delta;
        int vol = target.protVolatile;
        target.protVolatile = vol + 1;
        int m = target.protMethod(delta);
        int ov = target.protOverridden(delta);
        int w = target.protWidened(delta);
        int fin = target.protFinalInt;
        int refLen = target.protRef.length();
        return prev + vol + m + ov + w + fin + refLen;
    }

    public static int accessStatic(int delta) {
        int prev = Base.protStaticInt;
        Base.protStaticInt = prev + delta;
        int sm = Base.protStaticMethod(delta);
        return prev + sm + Base.protStaticFinalInt;
    }
}
