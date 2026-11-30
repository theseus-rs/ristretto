import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(10).dup().iconst(0).bipush(78).u1(0x4F).iconst(0).iaload().ireturn());
        Class<?> cls = new MemoryLoader().define("OpIASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 78) throw new AssertionError("JVMS.6.IASTORE expected 78, got " + res);
        System.out.println("JVMS.6.IASTORE passed");
    }
}
