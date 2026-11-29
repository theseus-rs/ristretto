import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFREM");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(10.0f).fconst(3.0f).u1(0x72).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFREM", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.FREM expected 1, got " + res);
        System.out.println("JVMS.6.FREM passed");
    }
}
