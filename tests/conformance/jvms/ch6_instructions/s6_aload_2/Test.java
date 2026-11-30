import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpALOAD_2");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.ldcString("xyz").u1(77).u1(44).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpALOAD_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 3) throw new AssertionError("JVMS.6.ALOAD_2 expected 3, got " + res);
        System.out.println("JVMS.6.ALOAD_2 passed");
    }
}
