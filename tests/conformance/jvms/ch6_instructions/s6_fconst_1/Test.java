import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFconst1");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(12).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFconst1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.FCONST_1 expected 1, got " + res);
        System.out.println("JVMS.6.FCONST_1 passed");
    }
}
