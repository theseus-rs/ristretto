import java.lang.invoke.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ConstantCallSite ccs = new ConstantCallSite(MethodHandles.constant(int.class, 1));
        if ((int) ccs.dynamicInvoker().invokeExact() != 1) throw new AssertionError("ccs");
        try { ccs.setTarget(MethodHandles.constant(int.class, 2)); throw new AssertionError("ccs mutable"); }
        catch (UnsupportedOperationException expected) {}

        MutableCallSite mcs = new MutableCallSite(MethodHandles.constant(int.class, 10));
        MethodHandle dyn = mcs.dynamicInvoker();
        if ((int) dyn.invokeExact() != 10) throw new AssertionError("mcs1");
        mcs.setTarget(MethodHandles.constant(int.class, 20));
        MutableCallSite.syncAll(new MutableCallSite[]{mcs});
        if ((int) dyn.invokeExact() != 20) throw new AssertionError("mcs2");

        VolatileCallSite vcs = new VolatileCallSite(MethodHandles.constant(int.class, 30));
        vcs.setTarget(MethodHandles.constant(int.class, 40));
        if ((int) vcs.dynamicInvoker().invokeExact() != 40) throw new AssertionError("vcs");
        System.out.println("API.INVOKE.CALL_SITES passed");
    }
}
