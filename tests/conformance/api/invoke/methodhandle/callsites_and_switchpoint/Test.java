import java.lang.invoke.ConstantCallSite;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandleProxies;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.MutableCallSite;
import java.lang.invoke.SwitchPoint;
import java.lang.invoke.VolatileCallSite;

public class Test {
    public interface IntOp {
        int compute(int x);
    }

    static int addTen(int x) { return x + 10; }
    static int mulThree(int x) { return x * 3; }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle mhAdd = l.findStatic(Test.class, "addTen", MethodType.methodType(int.class, int.class));
        MethodHandle mhMul = l.findStatic(Test.class, "mulThree", MethodType.methodType(int.class, int.class));

        ConstantCallSite ccs = new ConstantCallSite(mhAdd);
        System.out.println("CCS:" + (int) ccs.dynamicInvoker().invokeExact(5));

        MutableCallSite mcs = new MutableCallSite(mhAdd);
        MethodHandle dynM = mcs.dynamicInvoker();
        int before = (int) dynM.invokeExact(5);
        mcs.setTarget(mhMul);
        int after = (int) dynM.invokeExact(5);
        System.out.println("MCS:" + before + "->" + after);

        VolatileCallSite vcs = new VolatileCallSite(mhMul);
        int v1 = (int) vcs.dynamicInvoker().invokeExact(4);
        vcs.setTarget(mhAdd);
        int v2 = (int) vcs.dynamicInvoker().invokeExact(4);
        System.out.println("VCS:" + v1 + "->" + v2);

        SwitchPoint sp = new SwitchPoint();
        MethodHandle guarded = sp.guardWithTest(mhAdd, mhMul);
        int g1 = (int) guarded.invokeExact(7);
        SwitchPoint.invalidateAll(new SwitchPoint[] { sp });
        int g2 = (int) guarded.invokeExact(7);
        System.out.println("SP:" + g1 + "->" + g2 + "|VALID:" + sp.hasBeenInvalidated());

        IntOp proxy = MethodHandleProxies.asInterfaceInstance(IntOp.class, mhMul);
        System.out.println("PROXY:" + proxy.compute(6) + "|IS_WRAPPER:" + MethodHandleProxies.isWrapperInstance(proxy));
    }
}
