import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSHR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(-16L).iconst(2).u1(0x7B).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSHR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -4) throw new AssertionError("JVMS.6.LSHR expected -4, got " + res);
        System.out.println("JVMS.6.LSHR passed");
    }
}
