import java.lang.invoke.CallSite;
import java.lang.invoke.ConstantCallSite;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.util.concurrent.atomic.AtomicInteger;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static final AtomicInteger bsmCalls = new AtomicInteger();

    public static CallSite bsm(MethodHandles.Lookup lk, String name, MethodType type) throws Throwable {
        int n = bsmCalls.incrementAndGet();
        MethodHandle mh = MethodHandles.constant(int.class, n * 10);
        return new ConstantCallSite(mh);
    }

    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("IndyOnce")
                .version(52, 0)
                .withDefaultConstructor();
        int bsmRef = cb.cp().methodRef(
                "Test", "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;");
        int bsmMh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, bsmRef);
        int bsmIdx = cb.addBootstrapMethod(bsmMh);
        int indyIdx = cb.cp().invokeDynamic(bsmIdx, "compute", "()I");

        // public static int call() { return invokedynamic compute()I; }
        byte[] code = new byte[] {
            (byte) 0xBA, (byte) (indyIdx >> 8), (byte) indyIdx, 0, 0,
            (byte) 0xAC
        };
        cb.withMethodRawCode(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "call", "()I", 1, 0, code);

        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader());
        Class<?> cls = loader.define("IndyOnce", cb.build());
        java.lang.reflect.Method m = cls.getMethod("call");
        int r1 = (Integer) m.invoke(null);
        int r2 = (Integer) m.invoke(null);
        int r3 = (Integer) m.invoke(null);
        System.out.println("RESULTS:" + r1 + "," + r2 + "," + r3 + "|BSM_CALLS:" + bsmCalls.get());
    }
}
