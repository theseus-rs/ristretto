import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLdcW");
        int idx = cb.cp().integer(654321); cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(0x13).u2(idx).ireturn());
        Class<?> cls = new MemoryLoader().define("OpLdcW", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 654321) throw new AssertionError("JVMS.6.LDC_W expected 654321, got " + res);
        System.out.println("JVMS.6.LDC_W passed");
    }
}
