import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLconst0");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.u1(9).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLconst0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 0) throw new AssertionError("JVMS.6.LCONST_0 expected 0, got " + res);
        System.out.println("JVMS.6.LCONST_0 passed");
    }
}
