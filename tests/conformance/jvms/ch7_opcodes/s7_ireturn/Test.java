import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIreturn");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.bipush(99).u1(0xAC));
        Class<?> cls = new MemoryLoader().define("OpIreturn", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 99) throw new AssertionError("JVMS.7.IRETURN expected 99, got " + res);
        System.out.println("JVMS.7.IRETURN passed");
    }
}
