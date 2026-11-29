import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDstore");
        cb.withMethod(9, "run", "()I", 2, 6, c -> c.dconst(54.0d).u1(0x39).u1(4).dload(4).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDstore", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 54) throw new AssertionError("JVMS.7.DSTORE expected 54, got " + res);
        System.out.println("JVMS.7.DSTORE passed");
    }
}
