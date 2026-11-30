import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(11).dup().iconst(0).lconst(79L).lastore().iconst(0).u1(0x2F).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 79) throw new AssertionError("JVMS.6.LALOAD expected 79, got " + res);
        System.out.println("JVMS.6.LALOAD passed");
    }
}
