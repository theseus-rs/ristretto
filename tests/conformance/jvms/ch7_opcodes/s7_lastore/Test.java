import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(11).dup().iconst(0).lconst(80L).u1(0x50).iconst(0).laload().l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 80) throw new AssertionError("JVMS.7.LASTORE expected 80, got " + res);
        System.out.println("JVMS.7.LASTORE passed");
    }
}
