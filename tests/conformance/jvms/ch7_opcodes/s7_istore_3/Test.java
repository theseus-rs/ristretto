import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpISTORE_3");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.bipush(18).u1(62).u1(29).ireturn());
        Class<?> cls = new MemoryLoader().define("OpISTORE_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 18) throw new AssertionError("JVMS.7.ISTORE_3 expected 18, got " + res);
        System.out.println("JVMS.7.ISTORE_3 passed");
    }
}
