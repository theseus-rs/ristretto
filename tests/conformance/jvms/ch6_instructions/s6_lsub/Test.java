import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSUB");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(30L).lconst(11L).u1(0x65).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSUB", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 19) throw new AssertionError("JVMS.6.LSUB expected 19, got " + res);
        System.out.println("JVMS.6.LSUB passed");
    }
}
