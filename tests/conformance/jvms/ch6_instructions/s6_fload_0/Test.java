import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFLOAD_0");
        cb.withMethod(9, "run", "()I", 2, 1, c -> c.fconst(21.0f).u1(67).u1(34).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFLOAD_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 21) throw new AssertionError("JVMS.6.FLOAD_0 expected 21, got " + res);
        System.out.println("JVMS.6.FLOAD_0 passed");
    }
}
