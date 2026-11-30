import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFSTORE_0");
        cb.withMethod(9, "run", "()I", 2, 1, c -> c.fconst(22.0f).u1(67).u1(34).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFSTORE_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 22) throw new AssertionError("JVMS.7.FSTORE_0 expected 22, got " + res);
        System.out.println("JVMS.7.FSTORE_0 passed");
    }
}
