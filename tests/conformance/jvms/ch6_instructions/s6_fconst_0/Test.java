import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFconst0");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(11).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFconst0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 0) throw new AssertionError("JVMS.6.FCONST_0 expected 0, got " + res);
        System.out.println("JVMS.6.FCONST_0 passed");
    }
}
