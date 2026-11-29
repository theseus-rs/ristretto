import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpILOAD_3");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.bipush(17).u1(62).u1(29).ireturn());
        Class<?> cls = new MemoryLoader().define("OpILOAD_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 17) throw new AssertionError("JVMS.7.ILOAD_3 expected 17, got " + res);
        System.out.println("JVMS.7.ILOAD_3 passed");
    }
}
