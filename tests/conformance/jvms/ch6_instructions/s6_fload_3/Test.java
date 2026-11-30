import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFLOAD_3");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.fconst(21.0f).u1(70).u1(37).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFLOAD_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 21) throw new AssertionError("JVMS.6.FLOAD_3 expected 21, got " + res);
        System.out.println("JVMS.6.FLOAD_3 passed");
    }
}
