import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("LdcMissing");
        int idx = cb.cp().classInfo("NoSuchLdcClass");
        cb.withMethod(9, "run", "()Ljava/lang/Class;", 1, 0, c -> c.u1(0x12).u1(idx).areturn());
        try {
            new MemoryLoader().define("LdcMissing", cb.build()).getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.LDC.LINKING-100 passed");
    }
}
