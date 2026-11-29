import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIconst5");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(8).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIconst5", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 5) throw new AssertionError("JVMS.7.ICONST_5 expected 5, got " + res);
        System.out.println("JVMS.7.ICONST_5 passed");
    }
}
