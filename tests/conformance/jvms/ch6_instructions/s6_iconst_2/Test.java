import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIconst2");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(5).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIconst2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.6.ICONST_2 expected 2, got " + res);
        System.out.println("JVMS.6.ICONST_2 passed");
    }
}
