import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpALOAD_0");
        cb.withMethod(9, "run", "()I", 2, 1, c -> c.ldcString("xyz").u1(75).u1(42).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpALOAD_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 3) throw new AssertionError("JVMS.7.ALOAD_0 expected 3, got " + res);
        System.out.println("JVMS.7.ALOAD_0 passed");
    }
}
