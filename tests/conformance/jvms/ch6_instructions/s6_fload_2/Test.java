import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFLOAD_2");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.fconst(21.0f).u1(69).u1(36).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFLOAD_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 21) throw new AssertionError("JVMS.6.FLOAD_2 expected 21, got " + res);
        System.out.println("JVMS.6.FLOAD_2 passed");
    }
}
