import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIAND");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(0x0F).bipush(0x36).u1(0x7E).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIAND", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 6) throw new AssertionError("JVMS.7.IAND expected 6, got " + res);
        System.out.println("JVMS.7.IAND passed");
    }
}
