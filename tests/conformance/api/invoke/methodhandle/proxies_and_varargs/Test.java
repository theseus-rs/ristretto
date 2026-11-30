import java.lang.invoke.*;
public class Test {
    public interface Adder { int add(int a, int b); }
    public static int sum2(int a, int b) { return a + b; }
    public static int sumArr(int[] xs) { int s = 0; for (int x : xs) s += x; return s; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle h2 = l.findStatic(Test.class, "sum2", MethodType.methodType(int.class, int.class, int.class));
        Adder proxy = MethodHandleProxies.asInterfaceInstance(Adder.class, h2);
        if (proxy.add(3, 4) != 7) throw new AssertionError("proxy");
        MethodHandle spreader = h2.asSpreader(int[].class, 2);
        if ((int) spreader.invokeExact(new int[]{5, 6}) != 11) throw new AssertionError("spreader");
        MethodHandle hArr = l.findStatic(Test.class, "sumArr", MethodType.methodType(int.class, int[].class));
        MethodHandle collector = hArr.asCollector(int[].class, 3);
        if ((int) collector.invokeExact(1, 2, 3) != 6) throw new AssertionError("collector");
        System.out.println("API.INVOKE.PROXIES_AND_VARARGS passed");
    }
}
