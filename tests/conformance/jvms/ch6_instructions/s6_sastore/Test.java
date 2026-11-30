import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpSASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(9).dup().iconst(0).sipush(-301).u1(0x56).iconst(0).saload().ireturn());
        Class<?> cls = new MemoryLoader().define("OpSASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -301) throw new AssertionError("JVMS.6.SASTORE expected -301, got " + res);
        System.out.println("JVMS.6.SASTORE passed");
    }
}
