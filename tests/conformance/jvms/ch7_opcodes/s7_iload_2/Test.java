import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpILOAD_2");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.bipush(17).u1(61).u1(28).ireturn());
        Class<?> cls = new MemoryLoader().define("OpILOAD_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 17) throw new AssertionError("JVMS.7.ILOAD_2 expected 17, got " + res);
        System.out.println("JVMS.7.ILOAD_2 passed");
    }
}
