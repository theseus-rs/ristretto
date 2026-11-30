import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("LdcWMissing");
        int idx = cb.cp().classInfo("NoSuchLdcWClass");
        cb.withMethod(9, "run", "()Ljava/lang/Class;", 1, 0, c -> c.u1(0x13).u2(idx).areturn());
        try {
            new MemoryLoader().define("LdcWMissing", cb.build()).getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.LDC_W.LINKING-100 passed");
    }
}
