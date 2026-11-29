import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(7).dup().iconst(0).dconst(84.0d).u1(0x52).iconst(0).daload().d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 84) throw new AssertionError("JVMS.6.DASTORE expected 84, got " + res);
        System.out.println("JVMS.6.DASTORE passed");
    }
}
