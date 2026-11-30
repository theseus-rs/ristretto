import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLdc2W");
        int idx = cb.cp().longVal(98765L); cb.withMethod(9, "run", "()I", 2, 0, c -> c.u1(0x14).u2(idx).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLdc2W", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 98765) throw new AssertionError("JVMS.7.LDC2_W expected 98765, got " + res);
        System.out.println("JVMS.7.LDC2_W passed");
    }
}
