import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLstore");
        cb.withMethod(9, "run", "()I", 2, 6, c -> c.lconst(52L).u1(0x37).u1(4).lload(4).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLstore", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 52) throw new AssertionError("JVMS.7.LSTORE expected 52, got " + res);
        System.out.println("JVMS.7.LSTORE passed");
    }
}
