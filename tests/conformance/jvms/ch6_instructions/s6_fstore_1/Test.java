import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFSTORE_1");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.fconst(22.0f).u1(68).u1(35).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFSTORE_1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 22) throw new AssertionError("JVMS.6.FSTORE_1 expected 22, got " + res);
        System.out.println("JVMS.6.FSTORE_1 passed");
    }
}
