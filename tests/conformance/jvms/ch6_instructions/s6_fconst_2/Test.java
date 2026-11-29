import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFconst2");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(13).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFconst2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.6.FCONST_2 expected 2, got " + res);
        System.out.println("JVMS.6.FCONST_2 passed");
    }
}
