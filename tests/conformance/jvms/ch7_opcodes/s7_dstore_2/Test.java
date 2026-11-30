import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDSTORE_2");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.dconst(24.0d).u1(73).u1(40).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDSTORE_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 24) throw new AssertionError("JVMS.7.DSTORE_2 expected 24, got " + res);
        System.out.println("JVMS.7.DSTORE_2 passed");
    }
}
