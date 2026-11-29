import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpILOAD_0");
        cb.withMethod(9, "run", "()I", 2, 1, c -> c.bipush(17).u1(59).u1(26).ireturn());
        Class<?> cls = new MemoryLoader().define("OpILOAD_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 17) throw new AssertionError("JVMS.6.ILOAD_0 expected 17, got " + res);
        System.out.println("JVMS.6.ILOAD_0 passed");
    }
}
