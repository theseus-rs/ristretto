import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLdc");
        int idx = cb.cp().integer(123456); cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(0x12).u1(idx).ireturn());
        Class<?> cls = new MemoryLoader().define("OpLdc", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 123456) throw new AssertionError("JVMS.6.LDC expected 123456, got " + res);
        System.out.println("JVMS.6.LDC passed");
    }
}
