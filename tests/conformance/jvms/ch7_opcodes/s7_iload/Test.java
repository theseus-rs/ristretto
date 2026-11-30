import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIload");
        cb.withMethod(9, "run", "()I", 1, 6, c -> c.bipush(42).u1(0x36).u1(5).u1(0x15).u1(5).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIload", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 42) throw new AssertionError("JVMS.7.ILOAD expected 42, got " + res);
        System.out.println("JVMS.7.ILOAD passed");
    }
}
