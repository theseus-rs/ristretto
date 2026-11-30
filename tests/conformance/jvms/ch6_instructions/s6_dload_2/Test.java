import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDLOAD_2");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.dconst(23.0d).u1(73).u1(40).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDLOAD_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 23) throw new AssertionError("JVMS.6.DLOAD_2 expected 23, got " + res);
        System.out.println("JVMS.6.DLOAD_2 passed");
    }
}
