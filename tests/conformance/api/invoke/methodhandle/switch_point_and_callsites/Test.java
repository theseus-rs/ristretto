import java.lang.invoke.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Throwable {
        // SwitchPoint invalidation
        SwitchPoint sp = new SwitchPoint();
        Checks.assertFalse(sp.hasBeenInvalidated(), "initially valid");
        MethodHandle target = MethodHandles.constant(String.class, "fast");
        MethodHandle fallback = MethodHandles.constant(String.class, "slow");
        MethodHandle guarded = sp.guardWithTest(target, fallback);
        Checks.assertEquals((String) guarded.invokeExact(), "fast", "before invalidation");
        SwitchPoint.invalidateAll(new SwitchPoint[]{sp});
        Checks.assertTrue(sp.hasBeenInvalidated(), "invalidated");
        Checks.assertEquals((String) guarded.invokeExact(), "slow", "after invalidation");

        // MutableCallSite + syncAll + VolatileCallSite + ConstantCallSite
        MutableCallSite mcs = new MutableCallSite(MethodHandles.constant(int.class, 10));
        MethodHandle inv = mcs.dynamicInvoker();
        Checks.assertEquals((int) inv.invokeExact(), 10, "mcs initial");
        mcs.setTarget(MethodHandles.constant(int.class, 20));
        MutableCallSite.syncAll(new MutableCallSite[]{mcs});
        Checks.assertEquals((int) inv.invokeExact(), 20, "mcs updated");

        VolatileCallSite vcs = new VolatileCallSite(MethodHandles.constant(int.class, 1));
        Checks.assertEquals((int) vcs.dynamicInvoker().invokeExact(), 1, "vcs initial");
        vcs.setTarget(MethodHandles.constant(int.class, 2));
        Checks.assertEquals((int) vcs.dynamicInvoker().invokeExact(), 2, "vcs updated");

        ConstantCallSite ccs = new ConstantCallSite(MethodHandles.constant(int.class, 99));
        Checks.assertEquals((int) ccs.dynamicInvoker().invokeExact(), 99, "ccs");
        Checks.assertThrows(UnsupportedOperationException.class,
            () -> ccs.setTarget(MethodHandles.constant(int.class, 0)),
            "ConstantCallSite rejects setTarget");

        System.out.println("API.INVOKE.SWITCH_POINT_AND_CALLSITES passed");
    }
}
