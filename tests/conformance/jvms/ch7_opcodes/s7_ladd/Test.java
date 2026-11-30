import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLADD");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(10L).lconst(25L).u1(0x61).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLADD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 35) throw new AssertionError("JVMS.7.LADD expected 35, got " + res);
        System.out.println("JVMS.7.LADD passed");
    }
}
