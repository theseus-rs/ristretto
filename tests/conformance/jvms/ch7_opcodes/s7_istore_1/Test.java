import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpISTORE_1");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.bipush(18).u1(60).u1(27).ireturn());
        Class<?> cls = new MemoryLoader().define("OpISTORE_1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 18) throw new AssertionError("JVMS.7.ISTORE_1 expected 18, got " + res);
        System.out.println("JVMS.7.ISTORE_1 passed");
    }
}
