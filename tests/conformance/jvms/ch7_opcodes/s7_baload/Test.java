import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpBALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(8).dup().iconst(0).bipush(-5).bastore().iconst(0).u1(0x33).ireturn());
        Class<?> cls = new MemoryLoader().define("OpBALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -5) throw new AssertionError("JVMS.7.BALOAD expected -5, got " + res);
        System.out.println("JVMS.7.BALOAD passed");
    }
}
