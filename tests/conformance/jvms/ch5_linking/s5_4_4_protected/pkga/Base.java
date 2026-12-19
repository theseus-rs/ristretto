package pkga;

public class Base {
    protected int protInt = 10;
    protected final int protFinalInt = 77;
    protected String protRef = "base";
    protected volatile int protVolatile = 5;
    protected static int protStaticInt = 100;
    protected static final int protStaticFinalInt = 123;

    protected int protMethod(int x) {
        return x + protInt;
    }

    protected int protOverridden(int x) {
        return x + 1;
    }

    protected int protWidened(int x) {
        return x + 3;
    }

    protected static int protStaticMethod(int x) {
        return x + protStaticInt;
    }
}
