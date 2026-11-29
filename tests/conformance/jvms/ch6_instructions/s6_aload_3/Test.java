import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpALOAD_3");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.ldcString("xyz").u1(78).u1(45).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpALOAD_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 3) throw new AssertionError("JVMS.6.ALOAD_3 expected 3, got " + res);
        System.out.println("JVMS.6.ALOAD_3 passed");
    }
}
