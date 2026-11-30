import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(6).dup().iconst(0).fconst(82.0f).u1(0x51).iconst(0).faload().f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 82) throw new AssertionError("JVMS.7.FASTORE expected 82, got " + res);
        System.out.println("JVMS.7.FASTORE passed");
    }
}
