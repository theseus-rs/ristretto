import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpALOAD_1");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.ldcString("xyz").u1(76).u1(43).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpALOAD_1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 3) throw new AssertionError("JVMS.7.ALOAD_1 expected 3, got " + res);
        System.out.println("JVMS.7.ALOAD_1 passed");
    }
}
