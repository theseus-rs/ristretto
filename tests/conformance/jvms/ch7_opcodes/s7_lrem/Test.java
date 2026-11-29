import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLREM");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(-23L).lconst(5L).u1(0x71).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLREM", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -3) throw new AssertionError("JVMS.7.LREM expected -3, got " + res);
        System.out.println("JVMS.7.LREM passed");
    }
}
