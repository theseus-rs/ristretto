import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAstore");
        cb.withMethod(9, "run", "()I", 1, 6, c -> c.ldcString("abcd").u1(0x3A).u1(4).aload(4).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpAstore", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 4) throw new AssertionError("JVMS.6.ASTORE expected 4, got " + res);
        System.out.println("JVMS.6.ASTORE passed");
    }
}
