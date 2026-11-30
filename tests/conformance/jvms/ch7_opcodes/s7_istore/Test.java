import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIstore");
        cb.withMethod(9, "run", "()I", 1, 6, c -> c.bipush(51).u1(0x36).u1(4).iload(4).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIstore", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 51) throw new AssertionError("JVMS.7.ISTORE expected 51, got " + res);
        System.out.println("JVMS.7.ISTORE passed");
    }
}
