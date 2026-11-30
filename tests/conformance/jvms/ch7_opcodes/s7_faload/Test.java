import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(6).dup().iconst(0).fconst(81.0f).fastore().iconst(0).u1(0x30).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 81) throw new AssertionError("JVMS.7.FALOAD expected 81, got " + res);
        System.out.println("JVMS.7.FALOAD passed");
    }
}
