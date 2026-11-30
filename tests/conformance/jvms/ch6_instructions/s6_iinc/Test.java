import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIINC");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(10).istore(0).u1(0x84).u1(0).u1(7).iload(0).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIINC", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 17) throw new AssertionError("JVMS.6.IINC expected 17, got " + res);
        System.out.println("JVMS.6.IINC passed");
    }
}
