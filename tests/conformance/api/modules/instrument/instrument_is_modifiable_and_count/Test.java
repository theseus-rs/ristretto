import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.security.ProtectionDomain;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    private static Instrumentation INST;
    private static final AtomicInteger CALLS = new AtomicInteger();

    public static void premain(String args, Instrumentation inst) {
        INST = inst;
    }

    static class TargetA {}
    static class TargetB {}

    public static void main(String[] args) throws Exception {
        System.out.println("MOD_INT:" + INST.isModifiableClass(int.class));
        System.out.println("MOD_ARR:" + INST.isModifiableClass(String[].class));
        System.out.println("MOD_CLASS:" + INST.isModifiableClass(Test.class));

        ClassFileTransformer t1 = new ClassFileTransformer() {
            @Override
            public byte[] transform(ClassLoader loader, String className, Class<?> classBeingRedefined,
                    ProtectionDomain pd, byte[] classfileBuffer) {
                if ("Test$TargetA".equals(className) || "Test$TargetB".equals(className)) {
                    CALLS.incrementAndGet();
                }
                return null;
            }
        };
        INST.addTransformer(t1, true);
        Class<?> a = TargetA.class;
        INST.retransformClasses(a);
        int afterA = CALLS.get();
        boolean removed = INST.removeTransformer(t1);
        Class<?> b = TargetB.class;
        INST.retransformClasses(b);
        int afterB = CALLS.get();
        System.out.println("CALLS_A_GE_1:" + (afterA >= 1) + "|REMOVED:" + removed + "|AFTER_REMOVE_UNCHANGED:" + (afterB == afterA));
    }
}
