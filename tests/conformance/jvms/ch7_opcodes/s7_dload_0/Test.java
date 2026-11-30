import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDLOAD_0");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.dconst(23.0d).u1(71).u1(38).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDLOAD_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 23) throw new AssertionError("JVMS.7.DLOAD_0 expected 23, got " + res);
        System.out.println("JVMS.7.DLOAD_0 passed");
    }
}
