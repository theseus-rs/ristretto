import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLAND");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(0x0FL).lconst(0x36L).u1(0x7F).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLAND", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 6) throw new AssertionError("JVMS.6.LAND expected 6, got " + res);
        System.out.println("JVMS.6.LAND passed");
    }
}
