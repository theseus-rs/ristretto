import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDconst1");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.u1(15).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDconst1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.7.DCONST_1 expected 1, got " + res);
        System.out.println("JVMS.7.DCONST_1 passed");
    }
}
