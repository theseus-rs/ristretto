import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpBASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(8).dup().iconst(0).bipush(-6).u1(0x54).iconst(0).baload().ireturn());
        Class<?> cls = new MemoryLoader().define("OpBASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -6) throw new AssertionError("JVMS.7.BASTORE expected -6, got " + res);
        System.out.println("JVMS.7.BASTORE passed");
    }
}
