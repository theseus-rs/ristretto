import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpISTORE_2");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.bipush(18).u1(61).u1(28).ireturn());
        Class<?> cls = new MemoryLoader().define("OpISTORE_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 18) throw new AssertionError("JVMS.6.ISTORE_2 expected 18, got " + res);
        System.out.println("JVMS.6.ISTORE_2 passed");
    }
}
