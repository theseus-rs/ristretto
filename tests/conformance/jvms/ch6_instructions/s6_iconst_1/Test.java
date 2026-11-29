import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIconst1");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(4).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIconst1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.ICONST_1 expected 1, got " + res);
        System.out.println("JVMS.6.ICONST_1 passed");
    }
}
