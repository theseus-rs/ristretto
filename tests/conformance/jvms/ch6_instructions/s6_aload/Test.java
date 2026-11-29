import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAload");
        cb.withMethod(9, "run", "()I", 1, 6, c -> c.ldcString("hello").u1(0x3A).u1(5).u1(0x19).u1(5).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpAload", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 5) throw new AssertionError("JVMS.6.ALOAD expected 5, got " + res);
        System.out.println("JVMS.6.ALOAD passed");
    }
}
