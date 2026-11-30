import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIconst0");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(3).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIconst0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 0) throw new AssertionError("JVMS.6.ICONST_0 expected 0, got " + res);
        System.out.println("JVMS.6.ICONST_0 passed");
    }
}
