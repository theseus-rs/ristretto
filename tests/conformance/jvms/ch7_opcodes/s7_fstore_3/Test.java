import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFSTORE_3");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.fconst(22.0f).u1(70).u1(37).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFSTORE_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 22) throw new AssertionError("JVMS.7.FSTORE_3 expected 22, got " + res);
        System.out.println("JVMS.7.FSTORE_3 passed");
    }
}
