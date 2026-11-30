import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFLOAD_1");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.fconst(21.0f).u1(68).u1(35).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFLOAD_1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 21) throw new AssertionError("JVMS.6.FLOAD_1 expected 21, got " + res);
        System.out.println("JVMS.6.FLOAD_1 passed");
    }
}
