import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDSTORE_0");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.dconst(24.0d).u1(71).u1(38).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDSTORE_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 24) throw new AssertionError("JVMS.7.DSTORE_0 expected 24, got " + res);
        System.out.println("JVMS.7.DSTORE_0 passed");
    }
}
